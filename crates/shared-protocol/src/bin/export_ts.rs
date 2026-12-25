#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

use std::fs;
use std::path::Path;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let target = manifest_dir
        .join("../../apps/web/src/types/protocol.ts");

    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }

    let content = shared_protocol::export_typescript_declarations();
    fs::write(&target, &content)?;
    println!(
        "Exported {} bytes of Tsify TypeScript declarations to {}",
        content.len(),
        target.display()
    );
    Ok(())
}
