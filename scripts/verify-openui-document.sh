#!/usr/bin/env bash
# Compile the exact native OpenUI document builder independently of GPUI.
set -euo pipefail
script_dir="$(cd "$(dirname "$0")" && pwd)"
desktop_root="$(cd "$script_dir/.." && pwd)"
fixture_file="${1:?Pass a UTF-8 OpenUI fixture file}"
output_file="${2:-/private/tmp/company-os-openui-native.html}"
verification_dir="$(mktemp -d /private/tmp/zeron-openui-document.XXXXXX)"
trap 'rm -rf "$verification_dir"' EXIT
python3 - "$desktop_root" "$verification_dir" <<'PY'
from pathlib import Path
import json, sys
root, work = map(Path, sys.argv[1:])
(work / 'src').mkdir()
(work / 'Cargo.toml').write_text('[package]\nname = "zeron-openui-document-verification"\nversion = "0.1.0"\nedition = "2024"\n[dependencies]\nserde_json = "1"\n[workspace]\n')
module_path = json.dumps(str(root / 'crates/ui/src/openui_visualization.rs'))
(work / 'src/main.rs').write_text('''#![allow(dead_code)]
mod theme {
    #[derive(Default)]
    pub struct Theme;
}
mod html_visualization {
    pub const HEIGHT_TITLE_PREFIX: &str = "zeron-visual-height:";
    pub const MAX_SOURCE_BYTES: usize = 256 * 1024;
    pub struct Palette {
        pub bg: String, pub surface: String, pub text: String,
        pub muted: String, pub border: String, pub accent: String, pub dark: bool,
    }
    impl Palette {
        pub fn from_theme(_: &crate::theme::Theme) -> Self {
            Self { bg: "#101010".into(), surface: "#181818".into(), text: "#f0f0f0".into(),
                muted: "#a0a0a0".into(), border: "#303030".into(), accent: "#4c8dff".into(), dark: true }
        }
    }
}
#[path = ''' + module_path + ''']
mod openui_visualization;
fn main() {
    let args: Vec<String> = std::env::args().collect();
    let source = std::fs::read_to_string(&args[1]).unwrap();
    let document = openui_visualization::themed_document(&source, &theme::Theme).unwrap();
    assert!(document.len() < 2 * 1024 * 1024, "exceeds Linux inline transport cap");
    let command = serde_json::json!({"cmd":"load-html", "html": &document, "id": 1});
    let encoded = serde_json::to_vec(&command).unwrap().len();
    assert!(encoded < 4 * 1024 * 1024, "exceeds Linux encoded command cap");
    println!("Native document: {} bytes; encoded command: {} bytes", document.len(), encoded);
    std::fs::write(&args[2], document).unwrap();
    let compiled = openui_visualization::compiled_document(&theme::Theme).unwrap();
    std::fs::write(format!("{}.compiled.html", args[2]), compiled).unwrap();
}
''')
PY
RUSTC_WRAPPER='' CARGO_TARGET_DIR="$verification_dir/target" cargo test --offline --manifest-path "$verification_dir/Cargo.toml"
RUSTC_WRAPPER='' CARGO_TARGET_DIR="$verification_dir/target" cargo run --offline --manifest-path "$verification_dir/Cargo.toml" -- "$fixture_file" "$output_file"
printf 'Native browser fixture: %s\n' "$output_file"
