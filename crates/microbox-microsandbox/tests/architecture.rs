//! L1 architecture test (ADR-0002, CODING_STANDARDS "Runtime adapter rule"): types from the
//! microsandbox SDK (the `microsandbox` crate and its `microsandbox_*` crates) appear only in the
//! adapter module, `crates/microbox-microsandbox/src/sdk.rs`, and only this crate depends on
//! them.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::{Path, PathBuf};

/// The only source file that may name the SDK.
const ADAPTER_MODULE: &str = "crates/microbox-microsandbox/src/sdk.rs";
/// The only manifest that may depend on the SDK.
const ADAPTER_MANIFEST: &str = "crates/microbox-microsandbox/Cargo.toml";

/// The SDK's own dependencies whose error types the adapter reads: as runtime-specific as the SDK.
const SDK_ERROR_CRATES: [&str; 2] = ["oci_client", "reqwest"];

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

fn crate_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = fs::read_dir(workspace_root().join("crates"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.join("Cargo.toml").is_file())
        .collect();
    dirs.sort();
    assert!(
        dirs.len() >= 3,
        "expected the workspace crates, found {dirs:?}"
    );
    dirs
}

fn relative(path: &Path) -> String {
    let root = workspace_root().canonicalize().unwrap();
    path.canonicalize()
        .unwrap()
        .strip_prefix(&root)
        .unwrap()
        .to_string_lossy()
        .replace('\\', "/")
}

/// Every identifier in `source` (outside comments and literals) that names an SDK crate, with
/// its line number.
fn sdk_identifiers(source: &str) -> Vec<(usize, String)> {
    let chars: Vec<char> = source.chars().collect();
    let mut found = Vec::new();
    let mut line = 1;
    let mut i = 0;
    let at = |i: usize| chars.get(i).copied().unwrap_or('\0');
    while i < chars.len() {
        let c = chars[i];
        if c == '\n' {
            line += 1;
            i += 1;
        } else if c == '/' && at(i + 1) == '/' {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
        } else if c == '/' && at(i + 1) == '*' {
            let mut depth = 0;
            loop {
                if i >= chars.len() {
                    break;
                }
                if chars[i] == '/' && at(i + 1) == '*' {
                    depth += 1;
                    i += 2;
                } else if chars[i] == '*' && at(i + 1) == '/' {
                    depth -= 1;
                    i += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    if chars[i] == '\n' {
                        line += 1;
                    }
                    i += 1;
                }
            }
        } else if c == '"' {
            i += 1;
            while i < chars.len() && chars[i] != '"' {
                if chars[i] == '\\' {
                    i += 1;
                }
                if at(i) == '\n' {
                    line += 1;
                }
                i += 1;
            }
            i += 1;
        } else if c == '\'' {
            // A char literal ('x', '\n', '\u{..}') or a lifetime ('a).
            if at(i + 1) == '\\' {
                i += 2;
                while i < chars.len() && chars[i] != '\'' {
                    i += 1;
                }
                i += 1;
            } else if at(i + 2) == '\'' {
                i += 3;
            } else {
                i += 1;
            }
        } else if c.is_alphabetic() || c == '_' {
            let start = i;
            while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            let ident: String = chars[start..i].iter().collect();
            let raw_prefix = matches!(ident.as_str(), "r" | "br" | "cr");
            if raw_prefix && (at(i) == '#' || at(i) == '"') {
                let mut hashes = 0;
                while at(i) == '#' {
                    hashes += 1;
                    i += 1;
                }
                i += 1; // opening quote
                loop {
                    if i >= chars.len() {
                        break;
                    }
                    if chars[i] == '"' && (1..=hashes).all(|k| at(i + k) == '#') {
                        i += 1 + hashes;
                        break;
                    }
                    if chars[i] == '\n' {
                        line += 1;
                    }
                    i += 1;
                }
            } else if ident == "microsandbox"
                || ident.starts_with("microsandbox_")
                || SDK_ERROR_CRATES.contains(&ident.as_str())
            {
                found.push((line, ident));
            }
        } else {
            i += 1;
        }
    }
    found
}

#[test]
fn the_scanner_finds_sdk_paths_and_ignores_comments_and_literals() {
    let source = r##"
// microsandbox::Sandbox in a comment
/* microsandbox::Sandbox in a /* nested */ block comment */
const A: &str = "microsandbox::Sandbox";
const B: &str = r#"microsandbox_network::x "quoted" "#;
const C: char = 'm';
fn f<'a>(x: &'a str) {}
use microsandbox::Sandbox;
use oci_client::Client;
fn g() -> microsandbox_network::Policy { todo!() }
let microbox_microsandbox = 1;
"##;
    assert_eq!(
        sdk_identifiers(source),
        [
            (8, "microsandbox".to_owned()),
            (9, "oci_client".to_owned()),
            (10, "microsandbox_network".to_owned())
        ]
    );
}

#[test]
fn sdk_types_appear_only_in_the_adapter_module() {
    let mut files = Vec::new();
    for dir in crate_dirs() {
        for sub in ["src", "tests", "benches", "examples", "build.rs"] {
            let path = dir.join(sub);
            if path.is_file() {
                files.push(path);
            } else {
                rust_files(&path, &mut files);
            }
        }
    }
    assert!(files.len() > 20, "scanned too few files: {files:?}");
    let mut adapter_seen = false;
    let mut violations = Vec::new();
    for file in &files {
        let name = relative(file);
        let found = sdk_identifiers(&fs::read_to_string(file).unwrap());
        if name == ADAPTER_MODULE {
            adapter_seen = !found.is_empty();
            continue;
        }
        violations.extend(
            found
                .into_iter()
                .map(|(line, ident)| format!("{name}:{line}: `{ident}`")),
        );
    }
    assert!(
        adapter_seen,
        "the adapter module {ADAPTER_MODULE} was not scanned or uses no SDK type"
    );
    assert!(
        violations.is_empty(),
        "microsandbox SDK types outside the adapter module {ADAPTER_MODULE} (ADR-0002):\n{}",
        violations.join("\n")
    );
}

#[test]
fn no_production_crate_can_enable_the_contract_test_host_access() {
    // INV-10: `MicrosandboxRuntime::with_host_upstream` (host group access for the contract
    // test's own echo endpoint, bypassing the policy loader, which never binds a secret to the
    // host) exists only with the adapter's `l2` feature. It must stay off by default, and no
    // other crate (the CLI above all) may turn it on. Production host access is the policy's
    // host service (ADR-0012).
    let adapter = fs::read_to_string(workspace_root().join(ADAPTER_MANIFEST)).unwrap();
    let default = adapter
        .lines()
        .map(str::trim)
        .find(|l| l.starts_with("default"))
        .unwrap_or("");
    assert!(
        !default.contains("l2"),
        "the adapter enables `l2` by default: {default}"
    );
    for dir in crate_dirs() {
        let manifest = dir.join("Cargo.toml");
        let name = relative(&manifest);
        if name == ADAPTER_MANIFEST {
            continue;
        }
        let text = fs::read_to_string(&manifest).unwrap();
        assert!(
            !text.contains("dependencies.microbox-microsandbox]"),
            "{name}: declare the adapter inline, so this test can see its features"
        );
        for line in text.lines().map(str::trim) {
            assert!(
                !line.contains("microbox-microsandbox/l2")
                    && !(line.starts_with("microbox-microsandbox") && line.contains("features")),
                "{name} enables features of the adapter (the `l2` host access must never reach \
                 a production build, INV-10): {line}"
            );
        }
    }
}

#[test]
fn only_the_adapter_crate_depends_on_the_sdk() {
    for dir in crate_dirs() {
        let manifest = dir.join("Cargo.toml");
        let name = relative(&manifest);
        let text = fs::read_to_string(&manifest).unwrap();
        let deps: Vec<&str> = text
            .lines()
            .map(str::trim_start)
            .filter(|l| {
                ["microsandbox", "oci-client", "reqwest"]
                    .iter()
                    .any(|c| l.starts_with(c) || l.contains(&format!("package = \"{c}")))
            })
            .collect();
        if name == ADAPTER_MANIFEST {
            assert!(
                deps.iter()
                    .any(|d| d.starts_with("microsandbox = { version = \"=0.8.4\"")),
                "the adapter must pin the SDK exactly (ADR-0002): {deps:?}"
            );
        } else {
            assert!(deps.is_empty(), "{name} depends on the SDK: {deps:?}");
        }
    }
}
