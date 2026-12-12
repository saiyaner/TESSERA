use std::fs;
use std::path::Path;

fn main() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let target = manifest_dir
        .join("../../apps/web/src/types/protocol.ts");

    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).expect("create apps/web/src/types directory");
    }

    let content = shared_protocol::export_typescript_declarations();
    fs::write(&target, &content).expect("write apps/web/src/types/protocol.ts");
    println!(
        "Exported {} bytes of Tsify TypeScript declarations to {}",
        content.len(),
        target.display()
    );
}
