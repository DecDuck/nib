//! The Outline app: the notes in an Outline wiki, read through the nib
//! server (nib-server's `outline.rs` holds the wiki's address and key; the
//! tablet only ever talks to the nib server). Its UI is
//! `ui/apps/outline/outline.slint`, its state the `OutlineUi` global.
//!
//! - Home lists the collections; a collection lists its documents, nested.
//! - The field takes handwriting (`handwriting.rs`: the server reads it) or,
//!   with a finger, the keyboard. It searches (Outline's own search) or asks: a language model
//!   on the server looks the answer up in the notes and answers, streamed,
//!   with the documents it read listed under it to open. Asking again from
//!   an answer is a follow-up: the model sees the questions before it.
//! - A document is its text, laid out from the blocks the server read its
//!   Markdown into, and the documents it links to.
//!
//! Every page is a [`Screen`]: opening something keeps the one showing on a
//! stack, and Back puts it back as it was, scrolled where it was.

mod handwriting;

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use slint::{ComponentHandle as _, Global as _, Model as _, ModelRc, SharedString, VecModel};

use crate::app::{AppWindow, OutlineBlockRow, OutlineRow, OutlineUi};
use crate::apps::{App, AppCx, AppDef, Launch, PreviewCx};
use crate::calls::{CallId, Client, Cloud, Fail, Parts};
use crate::display::InputEvent;
use crate::library_ui::LibraryUi;
use crate::previews::Preview;
use crate::store::Item;

pub static APP: AppDef = AppDef {
    id: "outline",
    name: "Outline",
    icon: "doc-search",
    file_types: &[],
    new_kinds: &[],
    preview,
    make,
    start,
};

fn preview(_: &PreviewCx, _: &Item) -> Preview {
    Preview::None
}

fn make(_: &AppWindow, _: &str, _: &str) {}

/// The answer on screen is brought up to date at most this often while it
/// streams in: each change is a refresh.
const ANSWER_EVERY: Duration = Duration::from_millis(700);
/// Earlier questions and answers sent with a follow-up.
const HISTORY: usize = 10;
/// The longest an answer may take.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(300);

/// What a page shows, and how to load it again.
#[derive(Debug, Clone, PartialEq)]
enum Load {
    Home,
    Collection(String),
    Search(String),
    Document(String),
    Ask(String),
}

/// A page: everything `OutlineUi` shows of it.
#[derive(Clone)]
struct Screen {
    load: Load,
    title: String,
    subtitle: String,
    scroll: f32,
    loading: bool,
    message: String,
    rows: Vec<OutlineRow>,
    blocks: Vec<OutlineBlockRow>,
    links: Vec<OutlineRow>,
    answer: String,
    sources: Vec<OutlineRow>,
}

impl Screen {
    fn new(load: Load, title: impl Into<String>) -> Self {
        Screen {
            load,
            title: title.into(),
            subtitle: String::new(),
            scroll: 0.0,
            loading: true,
            message: String::new(),
            rows: Vec::new(),
            blocks: Vec::new(),
            links: Vec::new(),
            answer: String::new(),
            sources: Vec::new(),
        }
    }

    fn view(&self) -> &'static str {
        match self.load {
            Load::Home => "home",
            Load::Collection(_) => "collection",
            Load::Search(_) => "search",
            Load::Document(_) => "document",
            Load::Ask(_) => "ask",
        }
    }
}

fn model<T: Clone + 'static>(v: &[T]) -> ModelRc<T> {
    ModelRc::new(VecModel::from(v.to_vec()))
}

fn rows_of<T: Clone + 'static>(m: ModelRc<T>) -> Vec<T> {
    m.iter().collect()
}

/// Show `s`.
fn show(ui: &AppWindow, s: &Screen, can_back: bool) {
    let g = OutlineUi::get(ui);
    g.set_view(s.view().into());
    g.set_can_back(can_back);
    g.set_title(s.title.as_str().into());
    g.set_subtitle(s.subtitle.as_str().into());
    g.set_loading(s.loading);
    g.set_message(s.message.as_str().into());
    g.set_rows(model(&s.rows));
    g.set_blocks(model(&s.blocks));
    g.set_links(model(&s.links));
    g.set_answer(s.answer.as_str().into());
    g.set_sources(model(&s.sources));
    g.set_scroll(s.scroll);
}

/// The screen showing, as it is now (scrolled where it is).
fn capture(ui: &AppWindow, load: Load) -> Screen {
    let g = OutlineUi::get(ui);
    Screen {
        load,
        title: g.get_title().into(),
        subtitle: g.get_subtitle().into(),
        scroll: g.get_scroll(),
        loading: g.get_loading(),
        message: g.get_message().into(),
        rows: rows_of(g.get_rows()),
        blocks: rows_of(g.get_blocks()),
        links: rows_of(g.get_links()),
        answer: g.get_answer().into(),
        sources: rows_of(g.get_sources()),
    }
}

/// A request from the UI, applied on the next frame (it needs the server).
#[derive(Debug, Clone, PartialEq)]
enum Request {
    Go(Load),
    Back,
    Retry,
    /// Search or Ask with what the field says, once writing still unread is.
    Act(Act),
}

/// The field's two buttons.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Act {
    Search,
    Ask,
}

/// What an answer streams in.
enum Piece {
    Step(String),
    Source(String, String),
    Text(String),
}

#[derive(Default)]
struct State {
    /// The pages behind the one showing.
    stack: Vec<Screen>,
    /// What the page showing loads.
    load: Option<Load>,
    /// Counts pages shown, so a reply for one that is gone is dropped.
    shown: u64,
    call: Option<CallId>,
    /// This conversation's questions and answers, oldest first.
    history: Vec<(String, String)>,
    /// The answer so far, and when the screen last showed it.
    answer: String,
    answer_shown: Option<Instant>,
}

pub struct Outline {
    ui: slint::Weak<AppWindow>,
    writing: handwriting::Writing,
    /// A button tapped while writing was still being read: it goes when the
    /// reading comes.
    waiting: Option<Act>,
    requests: Rc<RefCell<Vec<Request>>>,
    state: Rc<RefCell<State>>,
}

fn start(ui: &AppWindow, _library: &Rc<LibraryUi>) -> Box<dyn App> {
    let g = OutlineUi::get(ui);
    let requests: Rc<RefCell<Vec<Request>>> = Rc::default();
    let weak = ui.as_weak();
    g.on_key(move |k| {
        let Some(ui) = weak.upgrade() else { return };
        let g = OutlineUi::get(&ui);
        g.set_field(edit(&g.get_field(), &k).into());
    });
    let q = requests.clone();
    g.on_search(move || q.borrow_mut().push(Request::Act(Act::Search)));
    let q = requests.clone();
    g.on_ask(move || q.borrow_mut().push(Request::Act(Act::Ask)));
    let q = requests.clone();
    g.on_open(move |row| {
        let id = row.id.to_string();
        let load = if row.icon == "folder" { Load::Collection(id) } else { Load::Document(id) };
        q.borrow_mut().push(Request::Go(load));
    });
    let q = requests.clone();
    g.on_back(move || q.borrow_mut().push(Request::Back));
    let q = requests.clone();
    g.on_retry(move || q.borrow_mut().push(Request::Retry));
    let weak = ui.as_weak();
    g.on_clear(move || {
        let Some(ui) = weak.upgrade() else { return };
        let g = OutlineUi::get(&ui);
        g.set_field(SharedString::new());
        g.set_hint(SharedString::new());
    });
    Box::new(Outline { ui: ui.as_weak(), writing: handwriting::Writing::default(), waiting: None, requests, state: Rc::default() })
}

/// `text` with key `k` typed: a character, or "back".
fn edit(text: &str, k: &str) -> String {
    let mut text = text.to_string();
    if k == "back" {
        text.pop();
    } else {
        text.push_str(k);
    }
    text
}

impl App for Outline {
    fn open(&mut self, cx: &mut AppCx, _launch: Launch) {
        // From the launcher: home, fresh.
        let ui = cx.ui();
        let g = OutlineUi::get(ui);
        g.set_typing(false);
        g.set_field(SharedString::new());
        g.set_hint(SharedString::new());
        g.set_inking(false);
        self.writing.reset(cx.cloud());
        self.waiting = None;
        let mut st = self.state.borrow_mut();
        st.stack.clear();
        st.history.clear();
        drop(st);
        self.go(cx.cloud(), ui, Load::Home, false);
    }

    /// The pen writes in the field; anywhere else it is a finger.
    fn pen(&mut self, cx: &mut AppCx, event: InputEvent) -> bool {
        self.writing.pen(cx, event)
    }

    fn frame(&mut self, cx: &mut AppCx) {
        let requests = std::mem::take(&mut *self.requests.borrow_mut());
        for r in requests {
            let ui = cx.ui();
            match r {
                // Writing not read yet is part of what was asked: read it
                // now, and go when it comes.
                Request::Act(act) if self.writing.busy() => {
                    self.waiting = Some(act);
                    self.writing.hurry();
                }
                Request::Act(act) => self.act(cx.cloud(), ui, act),
                Request::Go(load) => self.go(cx.cloud(), ui, load, true),
                Request::Back => self.back(cx.cloud(), ui),
                Request::Retry => {
                    let load = self.state.borrow().load.clone();
                    if let Some(load) = load {
                        self.go(cx.cloud(), ui, load, false);
                    }
                }
            }
        }
        if let Some(read) = self.writing.frame(cx) {
            let g = OutlineUi::get(cx.ui());
            match read {
                Ok(text) if text.trim().is_empty() => {
                    self.waiting = None;
                    g.set_hint("Nothing could be read there: try writing it again.".into());
                }
                Ok(text) => {
                    g.set_field(handwriting::append(&g.get_field(), &text).into());
                    g.set_hint(SharedString::new());
                }
                Err(fail) => {
                    self.waiting = None;
                    g.set_hint(format!("Couldn't read that. {}", why(&fail)).into());
                }
            }
        }
        if !self.writing.busy()
            && let Some(act) = self.waiting.take()
        {
            self.act(cx.cloud(), cx.ui(), act);
        }
    }
}

impl Outline {
    /// Search for, or ask, what the field says.
    fn act(&self, cloud: &Rc<Cloud>, ui: &AppWindow, act: Act) {
        let g = OutlineUi::get(ui);
        let text = g.get_field().trim().to_string();
        if text.is_empty() {
            let what = if act == Act::Ask { "a question" } else { "what to look for" };
            g.set_hint(format!("Write {what} in the box first.").into());
            return;
        }
        g.set_typing(false);
        g.set_hint(SharedString::new());
        let load = match act {
            Act::Search => Load::Search(text),
            Act::Ask => {
                // A question is asked once; a search stays to refine.
                g.set_field(SharedString::new());
                Load::Ask(text)
            }
        };
        self.go(cloud, ui, load, true);
    }

    /// Show the page `load` loads, and load it. With `keep`, the page
    /// showing goes on the stack, for Back.
    fn go(&self, cloud: &Rc<Cloud>, ui: &AppWindow, load: Load, keep: bool) {
        let mut st = self.state.borrow_mut();
        let running = st.call.take();
        if let Some(id) = running {
            cloud.cancel(id);
        }
        if keep && let Some(now) = st.load.clone() {
            let mut screen = capture(ui, now);
            // An answer left while it came is kept as far as it got (with
            // none yet, Back asks again).
            if matches!(screen.load, Load::Ask(_)) && running.is_some() && !st.answer.trim().is_empty() {
                screen.answer = st.answer.trim().to_string();
                screen.loading = false;
                screen.subtitle = "Stopped before the end".into();
            }
            st.stack.push(screen);
        }
        // Asking from anywhere but an answer starts a new conversation.
        if let Load::Ask(_) = &load
            && !matches!(st.load, Some(Load::Ask(_)))
        {
            st.history.clear();
        }
        st.load = Some(load.clone());
        st.shown += 1;
        let shown = st.shown;
        let can_back = !st.stack.is_empty();
        let title = match &load {
            Load::Home => "Outline".to_string(),
            Load::Search(q) => format!("“{q}”"),
            Load::Ask(q) => q.clone(),
            // From the row tapped, until the page comes.
            Load::Collection(_) | Load::Document(_) => String::new(),
        };
        let mut screen = Screen::new(load.clone(), title);
        if let Load::Ask(_) = load {
            screen.subtitle = "Looking through your notes…".into();
        }
        show(ui, &screen, can_back);
        drop(st);
        let call = match load {
            Load::Home => self.home(cloud, shown),
            Load::Collection(id) => self.collection(cloud, shown, id),
            Load::Search(q) => self.search(cloud, shown, q),
            Load::Document(id) => self.document(cloud, shown, id),
            Load::Ask(q) => self.ask(cloud, shown, q),
        };
        self.state.borrow_mut().call = Some(call);
    }

    fn back(&self, cloud: &Rc<Cloud>, ui: &AppWindow) {
        let mut st = self.state.borrow_mut();
        let Some(screen) = st.stack.pop() else { return };
        if let Some(id) = st.call.take() {
            cloud.cancel(id);
        }
        // Out of a follow-up: it is no longer part of the conversation.
        if let Some(Load::Ask(q)) = &st.load
            && st.history.last().is_some_and(|(asked, _)| asked == q)
        {
            st.history.pop();
        }
        if screen.loading || !screen.message.is_empty() {
            // It hadn't come when it was left: load it again.
            drop(st);
            return self.go(cloud, ui, screen.load, false);
        }
        st.load = Some(screen.load.clone());
        st.shown += 1;
        let can_back = !st.stack.is_empty();
        drop(st);
        show(ui, &screen, can_back);
    }

    /// Run `f` on the UI and the state if page `shown` still shows.
    fn when_shown(&self, shown: u64) -> impl Fn(&dyn Fn(&AppWindow, &mut State)) + 'static {
        let (weak, state) = (self.ui.clone(), self.state.clone());
        move |f: &dyn Fn(&AppWindow, &mut State)| {
            let Some(ui) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            if st.shown == shown {
                f(&ui, &mut st);
            }
        }
    }

    /// Show that loading failed.
    fn failed(ui: &AppWindow, st: &mut State, fail: &Fail) {
        st.call = None;
        let g = OutlineUi::get(ui);
        g.set_loading(false);
        g.set_message(why(fail).into());
    }

    fn home(&self, cloud: &Rc<Cloud>, shown: u64) -> CallId {
        let done = self.when_shown(shown);
        cloud.call(
            |c: Client| async move { reply(c.outline_collections().send().await).await },
            move |r| {
                done(&|ui, st| match &r {
                    Ok(list) => {
                        st.call = None;
                        let rows: Vec<OutlineRow> = list
                            .collections
                            .iter()
                            .map(|c| row(&c.id, &c.name, &c.description, 0, "folder"))
                            .collect();
                        let g = OutlineUi::get(ui);
                        g.set_loading(false);
                        if rows.is_empty() {
                            g.set_subtitle("There are no collections in Outline yet".into());
                        }
                        g.set_rows(model(&rows));
                    }
                    Err(fail) => Self::failed(ui, st, fail),
                })
            },
        )
    }

    fn collection(&self, cloud: &Rc<Cloud>, shown: u64, id: String) -> CallId {
        let done = self.when_shown(shown);
        cloud.call(
            move |c: Client| async move { reply(c.outline_collection().id(id).send().await).await },
            move |r| {
                done(&|ui, st| match &r {
                    Ok(tree) => {
                        st.call = None;
                        let rows: Vec<OutlineRow> =
                            tree.documents.iter().map(|d| row(&d.id, &d.title, "", d.depth as i32, "doc")).collect();
                        let g = OutlineUi::get(ui);
                        g.set_loading(false);
                        g.set_title(tree.collection.as_str().into());
                        g.set_subtitle(count(rows.len(), "document").into());
                        g.set_rows(model(&rows));
                    }
                    Err(fail) => Self::failed(ui, st, fail),
                })
            },
        )
    }

    fn search(&self, cloud: &Rc<Cloud>, shown: u64, query: String) -> CallId {
        let done = self.when_shown(shown);
        cloud.call(
            move |c: Client| async move { reply(c.outline_search().query(query).send().await).await },
            move |r| {
                done(&|ui, st| match &r {
                    Ok(found) => {
                        st.call = None;
                        let rows: Vec<OutlineRow> = found
                            .hits
                            .iter()
                            .map(|h| {
                                let detail = [h.collection.as_str(), h.context.as_str()]
                                    .into_iter()
                                    .filter(|s| !s.is_empty())
                                    .collect::<Vec<_>>()
                                    .join(" · ");
                                row(&h.id, &h.title, &detail, 0, "doc")
                            })
                            .collect();
                        let g = OutlineUi::get(ui);
                        g.set_loading(false);
                        g.set_subtitle(if rows.is_empty() { "Nothing found".into() } else { count(rows.len(), "document").into() });
                        g.set_rows(model(&rows));
                    }
                    Err(fail) => Self::failed(ui, st, fail),
                })
            },
        )
    }

    fn document(&self, cloud: &Rc<Cloud>, shown: u64, id: String) -> CallId {
        let done = self.when_shown(shown);
        cloud.call(
            move |c: Client| async move { reply(c.outline_document().id(id).send().await).await },
            move |r| {
                done(&|ui, st| match &r {
                    Ok(doc) => {
                        st.call = None;
                        let blocks: Vec<OutlineBlockRow> = doc
                            .blocks
                            .iter()
                            .map(|b| OutlineBlockRow {
                                kind: b.kind.as_str().into(),
                                text: b.text.as_str().into(),
                                depth: b.depth as i32,
                                mark: b.mark.as_str().into(),
                            })
                            .collect();
                        let links: Vec<OutlineRow> = doc.links.iter().map(|l| row(&l.id, &l.title, "", 0, "doc")).collect();
                        let g = OutlineUi::get(ui);
                        g.set_loading(false);
                        g.set_title(doc.title.as_str().into());
                        g.set_subtitle(subtitle(&doc.collection, &doc.updated).into());
                        g.set_blocks(model(&blocks));
                        g.set_links(model(&links));
                    }
                    Err(fail) => Self::failed(ui, st, fail),
                })
            },
        )
    }

    fn ask(&self, cloud: &Rc<Cloud>, shown: u64, question: String) -> CallId {
        let history: Vec<serde_json::Value> = {
            let mut st = self.state.borrow_mut();
            st.answer.clear();
            st.answer_shown = None;
            let skip = st.history.len().saturating_sub(HISTORY);
            st.history[skip..].iter().map(|(q, a)| serde_json::json!({ "question": q, "answer": a })).collect()
        };
        let body = serde_json::json!({ "question": question, "history": history });
        let (part, done) = (self.when_shown(shown), self.when_shown(shown));
        cloud.stream(
            move |client, parts: Parts<Piece>| ask(client, body, parts),
            move |piece: Piece| {
                part(&|ui, st| {
                    let g = OutlineUi::get(ui);
                    match &piece {
                        Piece::Step(s) => {
                            g.set_subtitle(format!("{s}…").into());
                            show_answer(ui, st);
                        }
                        Piece::Source(id, title) => {
                            let mut sources = rows_of(g.get_sources());
                            sources.push(row(id, title, "", 0, "doc"));
                            g.set_sources(model(&sources));
                        }
                        Piece::Text(t) => {
                            st.answer.push_str(t);
                            if st.answer_shown.is_none_or(|at| at.elapsed() >= ANSWER_EVERY) {
                                show_answer(ui, st);
                            }
                        }
                    }
                })
            },
            move |r: Result<(), Fail>| {
                done(&|ui, st| {
                    st.call = None;
                    let g = OutlineUi::get(ui);
                    g.set_loading(false);
                    g.set_subtitle(SharedString::new());
                    show_answer(ui, st);
                    match &r {
                        Ok(()) => {
                            if let Some(Load::Ask(q)) = st.load.clone() {
                                st.history.push((q, st.answer.trim().to_string()));
                            }
                        }
                        Err(fail) if st.answer.is_empty() => g.set_message(why(fail).into()),
                        Err(fail) => g.set_subtitle(format!("Cut off: {}", why(fail)).into()),
                    }
                })
            },
        )
    }
}

/// Bring the answer on screen up to date.
fn show_answer(ui: &AppWindow, st: &mut State) {
    let g = OutlineUi::get(ui);
    if g.get_answer().as_str() != st.answer.trim() {
        g.set_answer(st.answer.trim().into());
        g.set_loading(false);
    }
    st.answer_shown = Some(Instant::now());
}

fn row(id: &str, title: &str, detail: &str, depth: i32, icon: &str) -> OutlineRow {
    let title = if title.trim().is_empty() { "Untitled" } else { title };
    OutlineRow { id: id.into(), title: title.into(), detail: detail.into(), depth, icon: icon.into() }
}

fn count(n: usize, what: &str) -> String {
    if n == 1 { format!("1 {what}") } else { format!("{n} {what}s") }
}

/// A document's subtitle: its collection, and when it changed.
fn subtitle(collection: &str, updated: &str) -> String {
    let updated = (!updated.is_empty()).then(|| format!("Updated {updated}"));
    [Some(collection.to_string()).filter(|c| !c.is_empty()), updated].into_iter().flatten().collect::<Vec<_>>().join(" · ")
}

/// What went wrong, as the page says it.
fn why(fail: &Fail) -> String {
    match fail {
        Fail::SignedOut => "This tablet isn't signed in to a nib server. Sign in under Settings, Sync & account, to read your notes.".into(),
        Fail::Unreachable(_) => "The nib server can't be reached. Check the Wi-Fi, then try again.".into(),
        Fail::NotFound => "It isn't there any more, or this nib server doesn't know Outline yet (it may need updating).".into(),
        Fail::Server(m) => {
            let mut m = m.trim_end_matches('.').to_string();
            if let Some(first) = m.get(..1) {
                m = first.to_uppercase() + &m[1..];
            }
            if m.contains("isn't connected to Outline") {
                m.push_str(": set OUTLINE_URL and OUTLINE_API_KEY on the server");
            }
            format!("{m}.")
        }
    }
}

/// A generated client call's result.
async fn reply<T, E: std::fmt::Debug>(r: Result<nib_client::ResponseValue<T>, nib_client::Error<E>>) -> Result<T, Fail> {
    match r {
        Ok(v) => Ok(v.into_inner()),
        Err(e) => Err(fail_of(e).await),
    }
}

/// A generated client call's error, with the server's message when it gave
/// one (the spec has no error bodies, so the client doesn't read them).
async fn fail_of<E: std::fmt::Debug>(e: nib_client::Error<E>) -> Fail {
    if let nib_client::Error::UnexpectedResponse(r) = e {
        let code = r.status().as_u16();
        return match code {
            401 => Fail::SignedOut,
            404 => Fail::NotFound,
            _ => {
                let message = r.json::<serde_json::Value>().await.ok().and_then(|v| v["message"].as_str().map(String::from));
                Fail::Server(message.unwrap_or_else(|| format!("the server answered {code}")))
            }
        };
    }
    Fail::from(e)
}

/// Ask, on the network thread: post the question and hand on what streams back.
async fn ask(client: Client, body: serde_json::Value, parts: Parts<Piece>) -> Result<(), Fail> {
    use nib_client::ClientInfo as _;
    let mut response = client
        .client()
        .post(format!("{}/outline/ask", client.baseurl()))
        .json(&body)
        .timeout(ANSWER_TIMEOUT)
        .send()
        .await
        .map_err(|e| Fail::Unreachable(e.to_string()))?;
    match response.status().as_u16() {
        200..=299 => {}
        401 => return Err(Fail::SignedOut),
        404 => return Err(Fail::NotFound),
        code => {
            let message = response.json::<serde_json::Value>().await.ok().and_then(|v| v["message"].as_str().map(String::from));
            return Err(Fail::Server(message.unwrap_or_else(|| format!("the server answered {code}"))));
        }
    }
    let mut buf = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|e| Fail::Unreachable(e.to_string()))? {
        buf.extend_from_slice(&chunk);
        while let Some(end) = buf.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = buf.drain(..=end).collect();
            let Ok(v) = serde_json::from_slice::<serde_json::Value>(&line) else { continue };
            if let Some(t) = v["text"].as_str() {
                parts.send(Piece::Text(t.to_string()));
            } else if let Some(s) = v["step"].as_str() {
                parts.send(Piece::Step(s.to_string()));
            } else if let Some(id) = v["source"]["id"].as_str() {
                parts.send(Piece::Source(id.to_string(), v["source"]["title"].as_str().unwrap_or_default().to_string()));
            } else if let Some(e) = v["error"].as_str() {
                return Err(Fail::Server(e.to_string()));
            } else if v["done"] == true {
                return Ok(());
            }
        }
    }
    Err(Fail::Unreachable("the answer was cut off".into()))
}

/// Pages for the screenshots, as the server would fill them.
#[cfg(test)]
pub(crate) mod stage {
    use super::*;

    fn blocks(list: &[(&str, &str, i32, &str)]) -> Vec<OutlineBlockRow> {
        list.iter()
            .map(|(kind, text, depth, mark)| OutlineBlockRow { kind: (*kind).into(), text: (*text).into(), depth: *depth, mark: (*mark).into() })
            .collect()
    }

    pub fn home(ui: &AppWindow) {
        let mut s = Screen::new(Load::Home, "Outline");
        s.loading = false;
        s.rows = vec![
            row("c1", "Curse of the Ashen Crown", "Our Thursday campaign: sessions, people and places", 0, "folder"),
            row("c2", "House rules", "", 0, "folder"),
            row("c3", "World of Veyra", "Lore, maps and the gods", 0, "folder"),
        ];
        show(ui, &s, false);
    }

    pub fn search(ui: &AppWindow) {
        let mut s = Screen::new(Load::Search("vex".into()), "“vex”");
        s.loading = false;
        s.subtitle = "3 documents".into();
        s.rows = vec![
            row("d1", "Vex Thornwood", "Curse of the Ashen Crown · Tiefling rogue, owes the Gilded Hand 300 gp and won't say why", 0, "doc"),
            row("d2", "Session 14: The Sunken Library", "Curse of the Ashen Crown · Vex picked the lock on the archive door while the others held off the wights", 0, "doc"),
            row("d3", "The Gilded Hand", "World of Veyra · A thieves' guild in Port Calder; Vex was a member until last winter", 0, "doc"),
        ];
        show(ui, &s, true);
    }

    pub fn document(ui: &AppWindow) {
        let mut s = Screen::new(Load::Document("d1".into()), "Vex Thornwood");
        s.loading = false;
        s.subtitle = "Curse of the Ashen Crown · Updated 2026-12-10".into();
        s.blocks = blocks(&[
            ("p", "Tiefling rogue (arcane trickster), level 6. Played by Sam.", 0, ""),
            ("h2", "Background", 0, ""),
            ("p", "Grew up on the docks of Port Calder and ran with the Gilded Hand until last winter, when a job went wrong and her partner Ilsa was caught. Owes the guild 300 gp and won't say why.", 0, ""),
            ("quote", "“Locks are just puzzles that haven't met me yet.”", 0, ""),
            ("h2", "Gear", 0, ""),
            ("item", "Cloak of elvenkind", 0, "•"),
            ("item", "Thieves' tools (her mother's)", 0, "•"),
            ("item", "Engraved on the handle: I.T.", 1, "•"),
            ("h2", "Threads", 0, ""),
            ("item", "Find out where Ilsa is held", 0, "todo"),
            ("item", "Pay back the first 100 gp", 0, "done"),
        ]);
        s.links = vec![row("d3", "The Gilded Hand", "", 0, "doc"), row("d4", "Port Calder", "", 0, "doc")];
        show(ui, &s, true);
    }

    pub fn answer(ui: &AppWindow) {
        let mut s = Screen::new(Load::Ask("What does Vex owe the Gilded Hand, and why?".into()), "What does Vex owe the Gilded Hand, and why?");
        s.loading = false;
        s.answer = "Vex owes the Gilded Hand 300 gold. Your notes on Vex Thornwood don't say why, only that she won't tell, but The Gilded Hand says a job went wrong last winter and her partner Ilsa was caught: the guild holds Vex to the cost of it.\n\nShe has paid back the first 100 gp, so 200 is still owed.".into();
        s.sources = vec![row("d1", "Vex Thornwood", "", 0, "doc"), row("d3", "The Gilded Hand", "", 0, "doc")];
        show(ui, &s, true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typing_edits_the_field() {
        assert_eq!(edit("vex", " "), "vex ");
        assert_eq!(edit("vex", "back"), "ve");
        assert_eq!(edit("", "back"), "");
    }

    #[test]
    fn messages_read_well() {
        assert_eq!(why(&Fail::Server("this nib server isn't connected to Outline".into())),
            "This nib server isn't connected to Outline: set OUTLINE_URL and OUTLINE_API_KEY on the server.");
        assert_eq!(subtitle("Lore", "2026-12-10"), "Lore · Updated 2026-12-10");
        assert_eq!(subtitle("", ""), "");
        assert_eq!(count(1, "document"), "1 document");
        assert_eq!(row("x", " ", "", 0, "doc").title, "Untitled");
    }
}
