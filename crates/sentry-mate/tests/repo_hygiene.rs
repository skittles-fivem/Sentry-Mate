#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! Checks on the repository itself, not the program:
//! - every GitHub Action the image workflow runs is pinned to a full commit id, and the Rust base image in the
//!   Dockerfile to a digest: the build and publish jobs hold a token that can push `latest`, so a tag or branch
//!   moved upstream must not change what runs there;
//! - Dependabot proposes the bumps, so the pins don't go stale;
//! - the image takes the binary from the one Dockerfile stage the image workflow replaces with the binary it built;
//! - this public repo carries none of the markers that once came with the owner's car data or a local session path;
//! - example addresses are from the documentation range (192.0.2.x), never a private home range, except where the
//!   code that sorts addresses into home and outside is tested or described.

use std::path::{Path, PathBuf};

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap()
}

fn is_hex(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// What is wrong with one `uses:` value (the text after `uses:`, comment included), if anything.
fn bad_uses(value: &str) -> Option<String> {
    let (target, comment) = match value.split_once('#') {
        Some((t, c)) => (t.trim(), Some(c.trim())),
        None => (value.trim(), None),
    };
    let target = target.trim_matches(|c| c == '"' || c == '\'');
    if target.starts_with("./") {
        return None; // an action in this repo: pinned by the commit itself
    }
    if target.starts_with("docker://") {
        return match target.split_once("@sha256:") {
            Some((_, d)) if is_hex(d, 64) => None,
            _ => Some(format!("{target}: a docker:// action needs @sha256:<digest>")),
        };
    }
    let Some((_, git_ref)) = target.rsplit_once('@') else {
        return Some(format!("{target}: no ref at all"));
    };
    if !is_hex(git_ref, 40) {
        return Some(format!("{target}: `{git_ref}` is a tag or branch that can be moved; pin a full commit id"));
    }
    if comment.is_none_or(str::is_empty) {
        return Some(format!("{target}: say which version the commit is in a comment (`# v1.2.3`)"));
    }
    None
}

/// What is wrong with one Dockerfile's FROM lines.
fn bad_froms(dockerfile: &str) -> Vec<String> {
    let mut stages: Vec<String> = Vec::new();
    let mut bad = Vec::new();
    for line in dockerfile.lines() {
        let words: Vec<&str> = line.split_whitespace().collect();
        if words.first().is_none_or(|w| !w.eq_ignore_ascii_case("FROM")) {
            continue;
        }
        let rest: Vec<&str> = words[1..].iter().copied().filter(|w| !w.starts_with("--")).collect();
        let Some(image) = rest.first() else {
            bad.push(format!("{line}: no image"));
            continue;
        };
        let ok = *image == "scratch"
            || stages.iter().any(|s| s.eq_ignore_ascii_case(image))
            || image.split_once("@sha256:").is_some_and(|(_, d)| is_hex(d, 64));
        if !ok {
            bad.push(format!("{line}: pin the image by digest (`{image}@sha256:<digest>`)"));
        }
        if let Some(i) = rest.iter().position(|w| w.eq_ignore_ascii_case("AS"))
            && let Some(name) = rest.get(i + 1)
        {
            stages.push(name.to_string());
        }
    }
    bad
}

fn workflow_files() -> Vec<PathBuf> {
    let dir = repo().join(".github/workflows");
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "yml" || x == "yaml"))
        .collect();
    files.sort();
    files
}

/// The `uses:` values of a workflow file.
fn uses_values(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|l| {
            let t = l.trim_start().trim_start_matches("- ").trim_start();
            t.strip_prefix("uses:").map(|v| v.trim().to_string())
        })
        .collect()
}

#[test]
fn a_moved_tag_or_branch_is_refused() {
    // the refs the image workflow used to follow: each can be moved by whoever controls the action's repo
    for v in [
        "actions/checkout@v7",
        "dtolnay/rust-toolchain@stable",
        "docker/build-push-action@v7.4.0 # v7.4.0",
        "docker/login-action@8aa5831 # a short id is not unique",
        "docker/login-action",
        "docker://alpine:3",
        "github/codeql-action/init@main",
    ] {
        assert!(bad_uses(v).is_some(), "{v} passed");
    }
    // a full commit id with its version, an action of this repo, an image by digest
    for v in [
        "docker/login-action@8aa5831fb8d48d8f76594c7ddde61ae58019f550 # v4.8.0",
        "github/codeql-action/init@8aa5831fb8d48d8f76594c7ddde61ae58019f550 # v3",
        "./.github/actions/local",
        "docker://alpine@sha256:8d0e82abfdf9a38071e07cabc5afba4ddbe077631a80e4e742a760c38beadc33",
    ] {
        assert_eq!(bad_uses(v), None, "{v}");
    }
    assert!(bad_uses("docker/login-action@8aa5831fb8d48d8f76594c7ddde61ae58019f550").is_some(), "no version comment");

    let old = "FROM rust:1-alpine AS manifests\nFROM rust:1-alpine AS build\nFROM scratch\nCOPY --from=build /x /x\n";
    assert_eq!(bad_froms(old).len(), 2);
    let pinned = "FROM rust:1.100.0-alpine@sha256:8d0e82abfdf9a38071e07cabc5afba4ddbe077631a80e4e742a760c38beadc33 AS b\n\
                  FROM b AS c\nFROM --platform=linux/amd64 scratch\n";
    assert!(bad_froms(pinned).is_empty(), "{:?}", bad_froms(pinned));
    assert_eq!(bad_froms("FROM alpine@sha256:abc\n").len(), 1, "a short digest");
}

#[test]
fn every_action_is_pinned_to_a_commit() {
    let files = workflow_files();
    assert!(!files.is_empty());
    let mut bad = Vec::new();
    let mut seen = 0;
    for f in files {
        let text = std::fs::read_to_string(&f).unwrap();
        for v in uses_values(&text) {
            seen += 1;
            if let Some(why) = bad_uses(&v) {
                bad.push(format!("{}: {why}", f.file_name().unwrap().to_string_lossy()));
            }
        }
    }
    assert!(seen > 0, "no uses: lines found");
    assert!(bad.is_empty(), "unpinned actions:\n{}", bad.join("\n"));
}

#[test]
fn the_base_image_is_pinned_by_digest() {
    let text = std::fs::read_to_string(repo().join("Dockerfile")).unwrap();
    let bad = bad_froms(&text);
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// The Image workflow builds the binary on its runner (`.github/build-binary.sh`, in the Dockerfile's own pinned Rust
/// image) and passes it as the Dockerfile's `binary` stage; the image takes its files from that stage alone, so the
/// published image and a plain `docker build .` are made the same way from the same two layers.
#[test]
fn the_image_takes_its_binary_from_one_stage_the_workflow_replaces() {
    let docker = std::fs::read_to_string(repo().join("Dockerfile")).unwrap();
    assert!(docker.lines().any(|l| l.trim() == "FROM scratch AS binary"), "no `FROM scratch AS binary` stage");
    let last = docker.rsplit_once("\nFROM ").map(|(_, s)| s).unwrap();
    let copies: Vec<&str> = last.lines().filter(|l| l.trim_start().starts_with("COPY")).collect();
    assert!(!copies.is_empty() && copies.iter().all(|l| l.contains("--from=binary ")), "{copies:?}");
    let script = std::fs::read_to_string(repo().join(".github/build-binary.sh")).unwrap();
    assert!(script.contains("cargo build --release --locked -p sentry-mate"), "build-binary.sh builds otherwise");
    let flow = std::fs::read_to_string(repo().join(".github/workflows/image.yml")).unwrap();
    assert!(flow.contains(".github/build-binary.sh"), "image.yml does not build the binary with build-binary.sh");
    let builds = flow.matches("uses: docker/build-push-action@").count();
    let given = flow.matches("build-contexts: binary=${{ runner.temp }}/binary").count();
    assert!(builds > 0 && builds == given, "{given} of {builds} image builds get the binary built before");
}

/// The Image workflow builds the binary in the Dockerfile's `ci-rust` image (a rustc built for glibc, building for
/// musl: `.github/build-binary.sh`), a plain `docker build .` in its alpine one: both the same Rust, so a bump of one
/// alone (Dependabot proposes each by itself) fails here until the other is bumped too.
#[test]
fn the_two_rust_images_are_the_same_rust() {
    let docker = std::fs::read_to_string(repo().join("Dockerfile")).unwrap();
    let versions: Vec<(String, String)> = docker
        .lines()
        .filter_map(|l| {
            let w: Vec<&str> = l.split_whitespace().collect();
            let image = w.get(1)?.strip_prefix("rust:")?;
            let stage = w.last()?.to_string();
            (w[0].eq_ignore_ascii_case("FROM"))
                .then(|| (stage, image.split(['-', '@']).next().unwrap_or("").to_string()))
        })
        .collect();
    assert!(versions.iter().any(|(s, _)| s == "ci-rust"), "no `FROM rust:... AS ci-rust` in the Dockerfile");
    assert!(versions.len() >= 2 && versions.iter().all(|(_, v)| *v == versions[0].1), "{versions:?}");
    let script = std::fs::read_to_string(repo().join(".github/build-binary.sh")).unwrap();
    assert!(script.contains(r#"tolower($NF) == "ci-rust""#), "build-binary.sh does not build in the ci-rust image");
}

#[test]
fn dependabot_bumps_the_pins() {
    let text = std::fs::read_to_string(repo().join(".github/dependabot.yml")).unwrap();
    for eco in ["package-ecosystem: github-actions", "package-ecosystem: docker"] {
        assert!(text.contains(eco), "dependabot.yml has no `{eco}`");
    }
}

/// The repository's files: `git ls-files` when git is there (only what is committed or staged), else a walk.
fn repo_files(root: &Path) -> Vec<PathBuf> {
    if let Ok(out) = std::process::Command::new("git").arg("-C").arg(root).args(["ls-files", "-z"]).output()
        && out.status.success()
        && !out.stdout.is_empty()
    {
        return out
            .stdout
            .split(|b| *b == 0)
            .filter(|p| !p.is_empty())
            .map(|p| root.join(String::from_utf8_lossy(p).as_ref()))
            .collect();
    }
    let mut files = Vec::new();
    let mut dirs = vec![root.to_path_buf()];
    while let Some(d) = dirs.pop() {
        for e in std::fs::read_dir(&d).unwrap().flatten() {
            let p = e.path();
            let name = e.file_name();
            if matches!(name.to_str(), Some(".git" | "target" | "node_modules")) {
                continue;
            }
            match e.file_type() {
                Ok(t) if t.is_dir() => dirs.push(p),
                Ok(t) if t.is_file() => files.push(p),
                _ => {}
            }
        }
    }
    files
}

#[test]
fn no_owner_data_or_session_paths_in_the_repo() {
    let root = repo();
    let this = Path::new(file!()).file_name().unwrap().to_owned();
    // Phrases that came with real data from the owner's car or a local session before. (A real VIN, position or
    // log is never committed; these catch the wording that used to come with one, and fixed local paths.)
    let markers = [
        "/tmp/claude-",
        "agent-data/",
        "taken from a real minute",
        "VIN year code",
        "the owner's car",
        "owner's Model Y",
        "plugged in at home",
    ];
    let mut hits = Vec::new();
    for f in repo_files(&root) {
        if f.file_name() == Some(this.as_os_str()) {
            continue;
        }
        let Ok(text) = std::fs::read(&f) else { continue };
        let text = String::from_utf8_lossy(&text);
        for m in markers {
            if text.contains(m) {
                hits.push(format!("{}: {m:?}", f.strip_prefix(&root).unwrap_or(&f).display()));
            }
        }
    }
    assert!(hits.is_empty(), "owner data or local paths in the repo:\n{}", hits.join("\n"));
}

/// The private IPv4 addresses (10.x.x.x, 172.16-31.x.x, 192.168.x.x) written in `text` as dotted quads.
fn private_addresses(text: &str) -> Vec<String> {
    let b = text.as_bytes();
    let mut found = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if !b[i].is_ascii_digit() {
            i += 1;
            continue;
        }
        // one run of digits and dots; a quad is the whole run or nothing (so "1.10.0.0.1" and "10.0.0.1.2" aren't)
        let start = i;
        while i < b.len() && (b[i].is_ascii_digit() || b[i] == b'.') {
            i += 1;
        }
        let run = text[start..i].trim_end_matches('.');
        let parts: Vec<&str> = run.split('.').collect();
        if parts.len() != 4 || parts.iter().any(|p| p.is_empty() || p.len() > 3) {
            continue;
        }
        let Ok(o) = parts.iter().map(|p| p.parse::<u8>()).collect::<Result<Vec<u8>, _>>() else { continue };
        if std::net::Ipv4Addr::new(o[0], o[1], o[2], o[3]).is_private() {
            found.push(run.to_string());
        }
    }
    found
}

#[test]
fn private_addresses_are_found_whole() {
    let found = private_addresses("at 192.168.1.20, https://10.0.0.2:8883/x and ::ffff:172.31.255.254.");
    assert_eq!(found, ["192.168.1.20", "10.0.0.2", "172.31.255.254"]);
    let none = "192.0.2.20 203.0.113.5 172.15.0.1 172.32.0.1 192.169.0.1 11.0.0.1 127.0.0.1 1.10.0.0.1 10.0.0.1.2 10.0.0 \
                10.0.0.256 v10.1.2 10.0.0.1234";
    assert_eq!(private_addresses(none), Vec::<String>::new());
}

/// This is a public repo with made-up data: an example address is from the documentation range (192.0.2.x), so no
/// page, error text, doc or test shows what could be somebody's home network. The only private addresses are the
/// ones the home-network rule itself is tested and described with: those are listed here, file by file, and a
/// listed address that is gone has to leave the list too.
#[test]
fn example_addresses_are_from_the_documentation_range() {
    let allowed: [(&str, &[&str]); 5] = [
        // the rule that sorts addresses into home and outside, tested at the edges of each private range
        (
            "crates/accounts/tests/net.rs",
            &[
                "10.0.0.1",
                "10.255.255.255",
                "172.16.0.1",
                "172.31.255.254",
                "192.168.0.1",
                "192.168.255.255",
                "192.168.1.2",
                "10.0.0.9",
            ],
        ),
        // the two home devices the sign-in tests need the rule to call home
        ("crates/accounts/tests/common/mod.rs", &["192.168.1.20", "10.1.2.3"]),
        // the move's own home-network rule
        ("crates/moving/src/old.rs", &["10.1.2.3", "172.16.0.1", "192.168.1.30", "192.168.1.2"]),
        // the Wall Connector's local-network rule
        ("crates/wallconnector/src/http.rs", &["10.1.2.3", "172.16.0.1", "192.168.1.20", "192.168.1.2"]),
        // Docker's bridge gateway, which that rule takes for the home network
        ("docs/security.md", &["172.18.0.1"]),
    ];
    let root = repo();
    let this = Path::new(file!()).file_name().unwrap().to_owned();
    let mut hits = Vec::new();
    let mut seen: Vec<(String, Vec<String>)> = Vec::new();
    for f in repo_files(&root) {
        let rel = f.strip_prefix(&root).unwrap_or(&f).to_string_lossy().replace('\\', "/");
        // archived packs are kept as they were, and the bug hunt's record quotes what it found
        if f.file_name() == Some(this.as_os_str()) || rel.starts_with("ui/archived/") || rel == "docs/plans/bug-hunt.md"
        {
            continue;
        }
        let Ok(text) = std::fs::read(&f) else { continue };
        let found = private_addresses(&String::from_utf8_lossy(&text));
        if found.is_empty() {
            continue;
        }
        match allowed.iter().find(|(file, _)| *file == rel) {
            Some((_, list)) => {
                let mut want: Vec<&str> = list.to_vec();
                want.sort_unstable();
                want.dedup();
                let mut got: Vec<&str> = found.iter().map(String::as_str).collect();
                got.sort_unstable();
                got.dedup();
                if got != want {
                    hits.push(format!("{rel}: holds {got:?}, the list allows exactly {want:?}"));
                }
            }
            None => hits.push(format!("{rel}: {found:?}")),
        }
        seen.push((rel, found));
    }
    for (file, _) in allowed {
        if !seen.iter().any(|(rel, _)| rel == file) {
            hits.push(format!("{file}: listed, but it holds no private address any more"));
        }
    }
    assert!(hits.is_empty(), "private-range example addresses (use 192.0.2.x):\n{}", hits.join("\n"));
}

/// The fake-server switch of the `tesla`, `teslafi` and `release` crates (`test-endpoints`) is only for each crate's
/// own tests: no other manifest may turn it on, so a built server can only ever reach Tesla's, TeslaFi's and GitHub's
/// API hosts.
#[test]
fn only_the_tesla_crates_own_tests_point_it_at_a_fake_tesla() {
    let root = repo();
    let mut hits = Vec::new();
    for f in repo_files(&root) {
        if f.file_name().and_then(|n| n.to_str()) != Some("Cargo.toml") {
            continue;
        }
        let text = std::fs::read_to_string(&f).unwrap();
        let rel = f.strip_prefix(&root).unwrap_or(&f).display().to_string();
        let mut section = String::new();
        for line in text.lines() {
            let t = line.trim();
            if t.starts_with('[') {
                section = t.to_string();
                continue;
            }
            if !t.contains("test-endpoints") || t.starts_with('#') {
                continue;
            }
            let own = rel == "crates/tesla/Cargo.toml"
                || rel == "crates/teslafi/Cargo.toml"
                || rel == "crates/release/Cargo.toml";
            // a crate's dev-dependency on itself only
            let own_name = if rel.contains("teslafi") {
                "teslafi = "
            } else if rel.contains("release") {
                "release = "
            } else {
                "tesla = "
            };
            let own_dev = own && section == "[dev-dependencies]" && t.starts_with(own_name);
            let own_feature = own && section == "[features]" && t.starts_with("test-endpoints");
            if !own_dev && !own_feature {
                hits.push(format!("{rel} {section}: {t}"));
            }
        }
    }
    assert!(hits.is_empty(), "test-endpoints turned on outside the tesla crates' own tests:\n{}", hits.join("\n"));
}
