//! The nib server, for apps: [`Cloud::call`] and [`Cloud::stream`] run a
//! closure with a `nib-client` signed in as the tablet, each call a task of
//! its own on a network thread (so a long stream doesn't hold up the rest),
//! and hand what it returns to callbacks on the UI thread. The account comes
//! from Settings > Sync & account (`cloud_ui.rs`), which signs the tablet out
//! when a call's token is refused.
//!
//! For a request the generated client has no method for (a streamed reply),
//! `nib_client::ClientInfo` gives the `reqwest` client, already sending the
//! token, and the API's base URL.

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::future::Future;
use std::marker::PhantomData;
use std::pin::Pin;
use std::rc::{Rc, Weak};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;

pub use nib_client::Client;

pub use crate::cloud::Fail;
use crate::cloud::{Account, client};

type Task = Pin<Box<dyn Future<Output = ()> + Send>>;
/// A call, ready to run: given the client and where to report, the task.
type Run = Box<dyn FnOnce(Client, Reply) -> Task + Send>;

enum CallJob {
    Run { id: u64, client: Client, run: Run, reply: Reply },
    Cancel(u64),
}

enum CallOutcome {
    Part(u64, Box<dyn Any + Send>),
    /// The result, and whether the token was refused.
    Done(u64, Box<dyn Any + Send>, bool),
}

/// Where a running call reports to (the UI thread).
#[derive(Clone)]
struct Reply {
    id: u64,
    tx: Sender<CallOutcome>,
}

/// A stream's way to hand pieces to the UI thread as they arrive.
pub struct Parts<P> {
    reply: Reply,
    _p: PhantomData<fn(P)>,
}

impl<P: Send + 'static> Parts<P> {
    /// Hand `part` to the call's `part` callback.
    pub fn send(&self, part: P) {
        let _ = self.reply.tx.send(CallOutcome::Part(self.reply.id, Box::new(part)));
    }
}

/// A call in progress, for [`Cloud::cancel`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CallId(u64);

struct Pending {
    part: Option<Box<dyn FnMut(Box<dyn Any + Send>)>>,
    done: Box<dyn FnOnce(Box<dyn Any + Send>)>,
}

/// How often a running call's results are picked up.
const CALL_TICK: Duration = Duration::from_millis(50);

/// The server, for apps: run requests as the signed-in tablet.
///
/// ```ignore
/// cx.cloud().call(
///     |client| async move { client.me().send().await.map(|r| r.into_inner()).map_err(Fail::from) },
///     move |result| { /* on the UI thread */ },
/// );
/// ```
///
/// A refused token (401) signs the tablet out in Settings, as it would there.
/// Callbacks run from a timer that ticks only while calls are running.
pub struct Cloud {
    server: RefCell<String>,
    token: RefCell<String>,
    jobs: tokio::sync::mpsc::UnboundedSender<CallJob>,
    done: Receiver<CallOutcome>,
    done_tx: Sender<CallOutcome>,
    next: Cell<u64>,
    pending: RefCell<HashMap<u64, Pending>>,
    refused: Cell<bool>,
    timer: slint::Timer,
    me: Weak<Cloud>,
}

impl Cloud {
    /// Start the network thread, signed in as `account` (if it is).
    pub fn start(account: &Account) -> Rc<Self> {
        let (jobs, mut job_rx) = tokio::sync::mpsc::unbounded_channel::<CallJob>();
        let (done_tx, done) = mpsc::channel();
        std::thread::Builder::new()
            .name("nib-calls".into())
            .spawn(move || {
                let runtime = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
                    Ok(r) => r,
                    Err(e) => return eprintln!("nib-tablet: no network runtime: {e}"),
                };
                runtime.block_on(async move {
                    let mut running: HashMap<u64, tokio::task::AbortHandle> = HashMap::new();
                    while let Some(job) = job_rx.recv().await {
                        running.retain(|_, h| !h.is_finished());
                        match job {
                            CallJob::Run { id, client, run, reply } => {
                                running.insert(id, tokio::spawn(run(client, reply)).abort_handle());
                            }
                            CallJob::Cancel(id) => {
                                if let Some(h) = running.remove(&id) {
                                    h.abort();
                                }
                            }
                        }
                    }
                });
            })
            .expect("failed to start the network thread");
        Rc::new_cyclic(|me| Self {
            server: RefCell::new(account.server.clone()),
            token: RefCell::new(account.token.clone()),
            jobs,
            done,
            done_tx,
            next: Cell::new(0),
            pending: RefCell::new(HashMap::new()),
            refused: Cell::new(false),
            timer: slint::Timer::default(),
            me: me.clone(),
        })
    }

    /// Whether calls go anywhere: the tablet is signed in.
    pub fn signed_in(&self) -> bool {
        !self.server.borrow().is_empty() && !self.token.borrow().is_empty()
    }

    /// The account changed (Settings > Sync & account). Running calls carry on
    /// as they started.
    pub(crate) fn set_account(&self, account: &Account) {
        if *self.server.borrow() != account.server {
            *self.server.borrow_mut() = account.server.clone();
        }
        if *self.token.borrow() != account.token {
            *self.token.borrow_mut() = account.token.clone();
        }
    }

    /// The server and token calls go to (empty when signed out), for a
    /// request of its own (an update's download, longer than calls may take).
    pub(crate) fn account(&self) -> (String, String) {
        (self.server.borrow().clone(), self.token.borrow().clone())
    }

    /// True once after a call's token was refused.
    pub(crate) fn take_refused(&self) -> bool {
        self.refused.replace(false)
    }

    /// Run `request` with a client signed in as the tablet, then `done` with
    /// what it returned, on the UI thread. Not signed in: `done` gets
    /// [`Fail::SignedOut`] (on a later tick, never from inside `call`).
    pub fn call<T, F, Fut>(&self, request: F, done: impl FnOnce(Result<T, Fail>) + 'static) -> CallId
    where
        T: Send + 'static,
        F: FnOnce(Client) -> Fut + Send + 'static,
        Fut: Future<Output = Result<T, Fail>> + Send + 'static,
    {
        self.stream(move |client, _: Parts<()>| request(client), |_| {}, done)
    }

    /// Like [`call`](Self::call), for an answer that comes in pieces (a reply
    /// written as it is made): `request` hands each one to [`Parts::send`],
    /// and `part` gets them in order, before `done`.
    pub fn stream<P, T, F, Fut>(
        &self,
        request: F,
        mut part: impl FnMut(P) + 'static,
        done: impl FnOnce(Result<T, Fail>) + 'static,
    ) -> CallId
    where
        P: Send + 'static,
        T: Send + 'static,
        F: FnOnce(Client, Parts<P>) -> Fut + Send + 'static,
        Fut: Future<Output = Result<T, Fail>> + Send + 'static,
    {
        let id = self.next.get();
        self.next.set(id + 1);
        let pending = Pending {
            part: Some(Box::new(move |p| {
                if let Ok(p) = p.downcast::<P>() {
                    part(*p);
                }
            })),
            done: Box::new(move |r| match r.downcast::<Result<T, Fail>>() {
                Ok(r) => done(*r),
                Err(_) => done(Err(Fail::Server("the call was lost".into()))),
            }),
        };
        self.pending.borrow_mut().insert(id, pending);
        let reply = Reply { id, tx: self.done_tx.clone() };
        let client = if self.signed_in() { client(&self.server.borrow(), &self.token.borrow()).map_err(Fail::Unreachable) } else { Err(Fail::SignedOut) };
        match client {
            Ok(client) => {
                let run: Run = Box::new(move |client, reply| {
                    Box::pin(async move {
                        let parts = Parts { reply: reply.clone(), _p: PhantomData };
                        let result: Result<T, Fail> = request(client, parts).await;
                        let refused = matches!(result, Err(Fail::SignedOut));
                        let _ = reply.tx.send(CallOutcome::Done(reply.id, Box::new(result), refused));
                    })
                });
                let _ = self.jobs.send(CallJob::Run { id, client, run, reply });
            }
            Err(fail) => {
                // Not a refused token: nothing to sign out of.
                let result: Result<T, Fail> = Err(fail);
                let _ = reply.tx.send(CallOutcome::Done(id, Box::new(result), false));
            }
        }
        self.tick_while_pending();
        CallId(id)
    }

    /// Stop a call: neither of its callbacks runs.
    pub fn cancel(&self, id: CallId) {
        if self.pending.borrow_mut().remove(&id.0).is_some() {
            let _ = self.jobs.send(CallJob::Cancel(id.0));
        }
    }

    fn tick_while_pending(&self) {
        if self.timer.running() {
            return;
        }
        let me = self.me.clone();
        self.timer.start(slint::TimerMode::Repeated, CALL_TICK, move || {
            if let Some(cloud) = me.upgrade() {
                cloud.deliver();
            }
        });
    }

    /// Run the callbacks of whatever arrived. Callbacks may start calls.
    pub(crate) fn deliver(&self) {
        while let Ok(outcome) = self.done.try_recv() {
            match outcome {
                CallOutcome::Part(id, p) => {
                    // Out of the map while it runs, so it may start or cancel calls.
                    let Some(mut f) = self.pending.borrow_mut().get_mut(&id).and_then(|c| c.part.take()) else { continue };
                    f(p);
                    if let Some(c) = self.pending.borrow_mut().get_mut(&id) {
                        c.part = Some(f);
                    }
                }
                CallOutcome::Done(id, r, refused) => {
                    let Some(c) = self.pending.borrow_mut().remove(&id) else { continue };
                    if refused {
                        self.refused.set(true);
                    }
                    (c.done)(r);
                }
            }
        }
        if self.pending.borrow().is_empty() {
            self.timer.stop();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Deliver until `until` holds (2 s at most).
    fn wait(cloud: &Cloud, until: impl Fn() -> bool) {
        let end = std::time::Instant::now() + Duration::from_secs(2);
        while !until() && std::time::Instant::now() < end {
            std::thread::sleep(Duration::from_millis(5));
            cloud.deliver();
        }
        assert!(until(), "timed out");
    }

    fn signed_in() -> Account {
        // Never connected to: the calls below don't use the client.
        Account { server: "http://127.0.0.1:9".into(), token: "nib_x".into(), ..Default::default() }
    }

    #[test]
    fn calls_and_streams_come_back_on_this_thread() {
        let cloud = Cloud::start(&signed_in());
        let got = Rc::new(RefCell::new(Vec::<String>::new()));
        let g = got.clone();
        cloud.call(|_| async { Ok(42) }, move |r: Result<i32, Fail>| g.borrow_mut().push(format!("call {r:?}")));
        let (g, g2) = (got.clone(), got.clone());
        cloud.stream(
            |_, parts: Parts<&'static str>| async move {
                for w in ["one", "two", "three"] {
                    parts.send(w);
                    tokio::task::yield_now().await;
                }
                Ok(3)
            },
            move |p| g.borrow_mut().push(p.to_string()),
            move |r: Result<i32, Fail>| g2.borrow_mut().push(format!("stream {r:?}")),
        );
        wait(&cloud, || got.borrow().len() == 5);
        let got = got.borrow();
        assert!(got.contains(&"call Ok(42)".to_string()));
        let stream: Vec<&str> = got.iter().map(String::as_str).filter(|s| *s != "call Ok(42)").collect();
        assert_eq!(stream, ["one", "two", "three", "stream Ok(3)"]);
        assert!(!cloud.take_refused());
    }

    #[test]
    fn signed_out_calls_fail_without_signing_out() {
        let cloud = Cloud::start(&Account::default());
        let got = Rc::new(RefCell::new(None));
        let g = got.clone();
        cloud.call(|_| async { Ok(()) }, move |r| *g.borrow_mut() = Some(r));
        assert!(got.borrow().is_none(), "never from inside call");
        wait(&cloud, || got.borrow().is_some());
        assert_eq!(got.borrow_mut().take(), Some(Err(Fail::SignedOut)));
        assert!(!cloud.take_refused(), "there was no token to refuse");
    }

    #[test]
    fn refused_tokens_are_reported_and_cancelled_calls_are_quiet() {
        let cloud = Cloud::start(&signed_in());
        let got = Rc::new(Cell::new(0));
        let g = got.clone();
        let slow = cloud.call(
            |_| async {
                tokio::time::sleep(Duration::from_secs(60)).await;
                Ok(())
            },
            move |_| g.set(g.get() + 100),
        );
        cloud.cancel(slow);
        let g = got.clone();
        cloud.call(|_| async { Err::<(), _>(Fail::SignedOut) }, move |_| g.set(g.get() + 1));
        wait(&cloud, || got.get() > 0);
        assert_eq!(got.get(), 1);
        assert!(cloud.take_refused());
        assert!(cloud.pending.borrow().is_empty());
    }
}
