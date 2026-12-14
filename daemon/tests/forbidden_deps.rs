//! Guard: the crate must stay C-free so the house FreeBSD cross-compile
//! keeps working (rust-lld + extracted-linker-artifacts sysroot, no C toolchain).
//!
//! `ring`, `aws-lc-rs`/`aws-lc-sys` and `openssl-sys` compile vendored C —
//! they must never be *activated* dependencies. reqwest is banned for the
//! same reason (its rustls features hard-link ring/aws-lc-rs). TLS is rustls
//! with the RustCrypto provider (`rustls-rustcrypto`).
//!
//! Checked against `cargo tree --locked --target all -e normal` rather than a
//! raw Cargo.lock grep: rustls-webpki's optional `ring` dependency is always
//! listed in Cargo.lock without activation markers (inert, never compiled),
//! so a lock grep would false-fail. A crate in the tree output is one that
//! cargo would actually compile for some target — that is the cross-compile
//! breaker this guard exists to catch.

use std::collections::HashSet;
use std::process::Command;

const FORBIDDEN: [&str; 4] = ["ring", "aws-lc-rs", "aws-lc-sys", "openssl-sys"];

#[test]
fn no_c_compiling_deps_in_active_graph() {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_string());
    let out = Command::new(&cargo)
        .args(["tree", "--locked", "--target", "all", "-e", "normal"])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .expect("run cargo tree");
    assert!(
        out.status.success(),
        "cargo tree failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let tree = String::from_utf8_lossy(&out.stdout);
    let mut found = HashSet::new();
    for line in tree.lines() {
        let pkg = line.trim_start_matches(['├', '└', '│', '─', ' ', '┐']);
        if let Some((name, _)) = pkg.split_once(" v") {
            if FORBIDDEN.contains(&name) {
                found.insert(name.to_string());
            }
        }
    }
    assert!(
        found.is_empty(),
        "forbidden C-compiling dependencies are active in the graph: {found:?} — \
         the FreeBSD cross-compile requires a pure-Rust dependency tree"
    );
}
