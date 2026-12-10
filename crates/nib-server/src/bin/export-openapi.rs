use std::fs;
use std::path::PathBuf;

fn main() {
    let workspace_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("expected crates/nib-server inside workspace root")
        .to_path_buf();

    let out_path = workspace_root.join("openapi").join("openapi.json");
    if let Some(parent) = out_path.parent() {
        fs::create_dir_all(parent).expect("failed to create openapi directory");
    }

    let spec = nib_server::openapi_json();
    fs::write(&out_path, spec).expect("failed to write openapi.json");
    eprintln!("wrote {}", out_path.display());
}
