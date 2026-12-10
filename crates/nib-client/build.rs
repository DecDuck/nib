use std::env;
use std::fs;
use std::path::PathBuf;

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let spec_path = manifest_dir
        .parent()
        .and_then(|p| p.parent())
        .expect("expected crates/nib-client inside workspace root")
        .join("openapi")
        .join("openapi.json");

    println!("cargo:rerun-if-changed={}", spec_path.display());

    let file = fs::File::open(&spec_path).unwrap_or_else(|err| {
        panic!(
            "failed to open OpenAPI spec at {}: {err}. Run `cargo run -p nib-server --bin export-openapi` first.",
            spec_path.display()
        )
    });
    let spec = serde_json::from_reader(file).expect("failed to parse OpenAPI spec JSON");

    let mut settings = progenitor::GenerationSettings::default();
    settings.with_interface(progenitor::InterfaceStyle::Builder);

    let generator = progenitor::Generator::build(&settings, &spec)
        .expect("failed to initialize progenitor generator");
    let tokens = generator.generate_sdk().into_stream();
    let ast = syn::parse2(tokens).expect("failed to parse generated client tokens");
    let content = prettyplease::unparse(&ast);

    let out_file = PathBuf::from(env::var("OUT_DIR").unwrap()).join("codegen.rs");
    fs::write(out_file, content).expect("failed to write generated client code");
}
