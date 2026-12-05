//! remoru-client のビルドスクリプト。
//!
//! 1. `i18n/ja.json` を読み、全キーをフィールドに持つ Slint の `struct Strings` と
//!    `global Tr` を `OUT_DIR/strings.slint` に生成する（docs/design/03_architecture.md「配置 > exe」）。
//! 2. 対応する Rust 側のキー一覧・構築関数を `OUT_DIR/strings_gen.rs` に生成する。
//! 3. `OUT_DIR` を include path に足して `ui/app.slint` をコンパイルする。

use std::collections::BTreeMap;
use std::env;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

#[path = "src/i18n_ident.rs"]
mod i18n_ident;

fn main() {
    let manifest_dir =
        PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR が未設定"));
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR が未設定"));

    let ja_path = manifest_dir.join("../../i18n/ja.json");
    println!("cargo:rerun-if-changed={}", ja_path.display());

    let raw = fs::read_to_string(&ja_path)
        .unwrap_or_else(|e| panic!("{} を読めません: {e}", ja_path.display()));
    let entries: BTreeMap<String, String> = serde_json::from_str(&raw)
        .unwrap_or_else(|e| panic!("{} の JSON パースに失敗: {e}", ja_path.display()));

    let mut pairs: Vec<(String, String)> = Vec::with_capacity(entries.len());
    let mut seen: BTreeMap<String, String> = BTreeMap::new();
    for key in entries.keys() {
        let ident = i18n_ident::key_to_slint_ident(key).unwrap_or_else(|e| panic!("{e}"));
        if let Some(prev) = seen.insert(ident.clone(), key.clone()) {
            panic!("Slint 識別子が衝突しました: {prev:?} と {key:?} -> {ident:?}");
        }
        pairs.push((key.clone(), ident));
    }

    write_if_changed(&out_dir.join("strings.slint"), &generate_slint(&pairs));
    write_if_changed(&out_dir.join("strings_gen.rs"), &generate_rust(&pairs));

    // i_slint_backend_testing の ElementHandle（表示要素の検索）にはデバッグ情報が要る。
    // release ビルド（配布する exe）には付けない。
    let debug_info = env::var("PROFILE").is_ok_and(|p| p != "release");
    let config = slint_build::CompilerConfiguration::new()
        .with_include_paths(vec![out_dir])
        .with_debug_info(debug_info);
    slint_build::compile_with_config("ui/app.slint", config).expect("Slint のコンパイルに失敗");
}

fn generate_slint(pairs: &[(String, String)]) -> String {
    let mut buf = String::new();
    buf.push_str("// build.rs が i18n/ja.json から自動生成。手で編集しない。\n\n");
    buf.push_str("export struct Strings {\n");
    for (_, ident) in pairs {
        let _ = writeln!(buf, "    {ident}: string,");
    }
    buf.push_str("}\n\n");
    buf.push_str("export global Tr {\n");
    buf.push_str("    in property <Strings> s;\n");
    buf.push_str("}\n");
    buf
}

fn generate_rust(pairs: &[(String, String)]) -> String {
    let mut buf = String::new();
    buf.push_str("// build.rs が i18n/ja.json から自動生成。手で編集しない。\n\n");

    buf.push_str("/// `i18n/ja.json` の全キー（ソート済み）。\n");
    buf.push_str("pub const ALL_KEYS: &[&str] = &[\n");
    for (key, _) in pairs {
        let _ = writeln!(buf, "    {key:?},");
    }
    buf.push_str("];\n\n");

    buf.push_str("/// `(元のキー, Slint 識別子)` の対応表（ソート済み）。\n");
    buf.push_str("pub const KEY_IDENTS: &[(&str, &str)] = &[\n");
    for (key, ident) in pairs {
        let _ = writeln!(buf, "    ({key:?}, {ident:?}),");
    }
    buf.push_str("];\n\n");

    buf.push_str("/// 任意のルックアップ関数で Slint の `Strings` 構造体を組み立てる。\n");
    buf.push_str(
        "pub fn build_strings(mut lookup: impl FnMut(&str) -> String) -> crate::ui::Strings {\n",
    );
    buf.push_str("    crate::ui::Strings {\n");
    for (key, ident) in pairs {
        let field = ident.replace('-', "_");
        let _ = writeln!(buf, "        {field}: lookup({key:?}).into(),");
    }
    buf.push_str("    }\n");
    buf.push_str("}\n");
    buf
}

fn write_if_changed(path: &Path, content: &str) {
    if fs::read_to_string(path).ok().as_deref() == Some(content) {
        return;
    }
    fs::write(path, content).unwrap_or_else(|e| panic!("{} の書き込みに失敗: {e}", path.display()));
}
