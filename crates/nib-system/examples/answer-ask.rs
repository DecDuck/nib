//! On the tablet: answer the waiting `homekey` password request with stdin's
//! first line, as nib's passcode screen does (`nib_system::answer_asks`).
//! A test tool: `printf '%s\n' 12345678 | answer-ask`.

fn main() -> std::io::Result<()> {
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    let id = std::env::args().nth(1).unwrap_or_else(|| nib_system::HOMEKEY.into());
    let n = nib_system::answer_asks(std::path::Path::new(nib_system::ASK_DIR), &id, line.trim_end_matches('\n'))?;
    println!("answered {n} request(s) with Id={id}");
    Ok(())
}
