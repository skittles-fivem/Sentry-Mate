//! The `index.html` a pack serves, rewritten once when the pack is loaded so its pages load fast and update at once:
//!
//! - Every `src="/..."` and `href="/..."` that names a file of the pack points to it under
//!   `/_v/<version>/` instead ([`PREFIX`]; the version is a hash of all of the pack's files), which is cached for good:
//!   a new build or pack gives new addresses. The files it loads use relative addresses (`./x.js`, `fonts/x.woff2`),
//!   so they are under the same prefix; `index.html` itself is checked again on every load.
//! - The modules the first page needs (the static `import`s of each `<script type="module">`, all the way down) are
//!   named with `<link rel="modulepreload">` after it, so the browser asks for them all at once instead of one
//!   level after another.
//! - What each page needs beside its own module is named in one `<meta name="sentry-mate-page-files">`
//!   ([`PAGE_FILES_META`]), for a bundled pack: the router asks for a page's module and the chunks it imports at once
//!   (core/router.js), instead of learning of the chunks from the module.
//! - The build of the interface the server runs ([`super::Packs::build`], the value of [`super::BUILD_HEADER`]) is
//!   named in `<meta name="sentry-mate-build">` ([`BUILD_META`]) right after `<head>` (a page with no `<head>`, which
//!   HTML allows: before its first tag that is no doctype, comment or `<html>`): the page knows which build it
//!   was loaded from, so a page a cache kept from before an update (the service worker's kept page) can tell that
//!   the server runs another one and load itself again (ui/shared/build.js).
//!
//! Nothing else changes: a page that works served as it is works rewritten.

use bytes::Bytes;
use std::collections::HashMap;

/// Where a pack's files are under their version: `/_v/<version>/<path>`.
pub const PREFIX: &str = "/_v/";

/// The name of the `<meta>` that says which build a page was served from.
pub const BUILD_META: &str = "sentry-mate-build";

/// The name of the `<meta>` that says which chunks each page needs ([`page_files`]).
pub const PAGE_FILES_META: &str = "sentry-mate-page-files";

/// Where the bundler puts the code pages share (ui/tools/bundle: `core/c-<hash>.js`).
const CHUNK: (&str, &str) = ("core/c-", ".js");

/// Modules preloaded at most (a pack with more still works; they just load as the browser finds them).
const MAX_PRELOADS: usize = 200;

/// `html` with the pack's files under `/_v/<version>/`, its first modules preloaded and the `build` it is served
/// from named ([`BUILD_META`]; not when `build` is empty or holds anything but letters, digits, `-` and `_`).
/// `pages` are the bundled page modules (`pages/car.js`), whose chunks are named ([`PAGE_FILES_META`]; none: no
/// meta). `has` says whether the pack has a file (`core/app.js`), `read` gives its bytes.
pub fn rewrite(
    html: &str,
    version: &str,
    build: &str,
    pages: &[&str],
    has: &dyn Fn(&str) -> bool,
    read: &dyn Fn(&str) -> Option<Bytes>,
) -> String {
    let prefix = format!("{PREFIX}{version}/");
    let mut out = String::with_capacity(html.len() + 4096);
    let mut rest = html;
    // the links of a module script, held until its end tag: between the two tags they would be the script's text
    let mut after_script = String::new();
    let mut named = build.is_empty() || !build.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    while let Some(start) = rest.find('<') {
        out.push_str(&rest[..start]);
        let tag_end = match rest[start..].find('>') {
            Some(e) => start + e + 1,
            None => break,
        };
        let tag = &rest[start..tag_end];
        // a page with no <head> (HTML allows it): the meta goes before the first tag that is no doctype, comment or <html>
        if !named && !is_head(tag) && !tag.starts_with("<!") && !tag.starts_with("<?") && !opens(tag, b"html") {
            out.push_str(&format!("\n  <meta name=\"{BUILD_META}\" content=\"{build}\">"));
            named = true;
        }
        out.push_str(&rewrite_tag(tag, &prefix, has));
        if !named && is_head(tag) {
            out.push_str(&format!("\n  <meta name=\"{BUILD_META}\" content=\"{build}\">"));
            named = true;
        }
        if opens(tag, b"/script") {
            out.push_str(&std::mem::take(&mut after_script));
        }
        if let Some(entry) = module_entry(tag).filter(|p| has(p)) {
            let mut graph = Graph { has, read, imports: HashMap::new() };
            let first = graph.of(&entry);
            for m in &first {
                after_script.push_str(&format!("\n  <link rel=\"modulepreload\" href=\"{prefix}{m}\">"));
            }
            let files = page_files(&mut graph, pages, &first);
            if !files.is_empty() {
                after_script.push_str(&format!("\n  <meta name=\"{PAGE_FILES_META}\" content=\"{files}\">"));
            }
        }
        rest = &rest[tag_end..];
    }
    out.push_str(rest);
    out
}

/// `html` with `/first.css` linked right before the page's link of `/app.css`, for an uploaded pack whose own page is
/// laid over the built-in `app.css`: a page made before that sheet was parted in two links `app.css` alone, and the
/// fonts stand in `first.css`. A page that names `first.css` itself, or links no `/app.css`, stays as it is.
pub fn link_first_css(html: &str) -> String {
    if html.contains("first.css") {
        return html.to_string();
    }
    let mut at = 0;
    while let Some(i) = html[at..].find('<') {
        let start = at + i;
        let rest = &html[start..];
        let end = if rest.starts_with("<!--") { rest.find("-->") } else { rest.find('>') };
        let Some(end) = end else { break };
        let tag = &rest[..end + 1];
        let app = ["\"/app.css", "'/app.css"].iter().any(|a| tag.contains(a));
        if app && opens(tag, b"link") && tag.contains("stylesheet") {
            return format!("{}<link rel=\"stylesheet\" href=\"/first.css\">{rest}", &html[..start]);
        }
        at = start + end + 1;
    }
    html.to_string()
}

/// What each page of `pages` needs beside its module and the modules the first page loads (`first`): the chunks by
/// their hash, then each page's id with the places of its chunks in that list (`AAA BBB;car 0 1;drives 0`). A page
/// that needs none is left out; empty when none needs any.
fn page_files(graph: &mut Graph<'_>, pages: &[&str], first: &[String]) -> String {
    let word = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    let mut chunks: Vec<String> = Vec::new();
    let mut out = String::new();
    for page in pages {
        let id = page.strip_prefix("pages/").and_then(|p| p.strip_suffix(".js")).filter(|id| word(id));
        let Some(id) = id else { continue };
        let mut places = String::new();
        for m in graph.of(page) {
            if first.contains(&m) {
                continue;
            }
            let hash = m.strip_prefix(CHUNK.0).and_then(|m| m.strip_suffix(CHUNK.1)).filter(|h| word(h));
            let Some(hash) = hash else { continue };
            let at = chunks.iter().position(|c| c == hash).unwrap_or(chunks.len());
            if at == chunks.len() {
                chunks.push(hash.to_string());
            }
            places.push_str(&format!(" {at}"));
        }
        if !places.is_empty() {
            out.push_str(&format!(";{id}{places}"));
        }
    }
    if chunks.is_empty() { String::new() } else { format!("{}{out}", chunks.join(" ")) }
}

/// Whether a tag opens `<head>` (`<head>` or `<head ...>`, any case).
fn is_head(tag: &str) -> bool {
    opens(tag, b"head")
}

/// Whether a tag opens the element `name` (lowercase letters: `<name>` or `<name ...>`, any case).
fn opens(tag: &str, name: &[u8]) -> bool {
    let t = tag.as_bytes();
    let n = name.len();
    t.len() > n + 1
        && t[0] == b'<'
        && t[1..=n].eq_ignore_ascii_case(name)
        && matches!(t[n + 1], b'>' | b' ' | b'\t' | b'\n' | b'\r' | b'/')
}

/// A tag with its `src` and `href` values that name a pack file put under `prefix`. Comments and the text between
/// tags are left alone.
fn rewrite_tag(tag: &str, prefix: &str, has: &dyn Fn(&str) -> bool) -> String {
    if tag.starts_with("<!") {
        return tag.to_string();
    }
    let mut out = String::with_capacity(tag.len() + 32);
    let mut rest = tag;
    loop {
        let found = ["src=", "href="].iter().filter_map(|a| rest.find(a).map(|i| (i, a.len()))).min();
        let Some((i, len)) = found else { break };
        // an attribute name starts after a space
        let attr_start = i == 0 || rest.as_bytes()[i - 1].is_ascii_whitespace();
        let after = &rest[i + len..];
        let quote = after.chars().next().filter(|c| *c == '"' || *c == '\'');
        let (Some(q), true) = (quote, attr_start) else {
            out.push_str(&rest[..i + len]);
            rest = after;
            continue;
        };
        let value_end = after[1..].find(q).map(|e| e + 1);
        let Some(value_end) = value_end else { break };
        let value = &after[1..value_end];
        out.push_str(&rest[..i + len + 1]);
        let path = value.split(['?', '#']).next().unwrap_or("");
        match path.strip_prefix('/') {
            Some(p) if !p.starts_with('/') && !value.starts_with(PREFIX) && !p.is_empty() && has(p) => {
                out.push_str(prefix);
                out.push_str(&value[1..]);
            }
            _ => out.push_str(value),
        }
        out.push(q);
        rest = &after[value_end + 1..];
    }
    out.push_str(rest);
    out
}

/// The pack path of a `<script type="module" src="/...">`.
fn module_entry(tag: &str) -> Option<String> {
    if !tag.starts_with("<script") || !(tag.contains("type=\"module\"") || tag.contains("type='module'")) {
        return None;
    }
    let i = tag.find(" src=")? + 5;
    let q = tag[i..].chars().next()?;
    let v = &tag[i + 1..];
    let v = &v[..v.find(q)?];
    v.strip_prefix('/').filter(|p| !p.starts_with('/')).map(|p| p.split(['?', '#']).next().unwrap_or(p).to_string())
}

/// The static imports of a pack's modules, each module read once.
struct Graph<'a> {
    has: &'a dyn Fn(&str) -> bool,
    read: &'a dyn Fn(&str) -> Option<Bytes>,
    /// A module -> the pack files it imports.
    imports: HashMap<String, Vec<String>>,
}

impl Graph<'_> {
    fn imports_of(&mut self, file: &str) -> Vec<String> {
        if let Some(known) = self.imports.get(file) {
            return known.clone();
        }
        let src = (self.read)(file).unwrap_or_default();
        let found: Vec<String> = static_imports(&String::from_utf8_lossy(&src))
            .iter()
            .filter_map(|spec| resolve(file, spec))
            .filter(|p| (self.has)(p))
            .collect();
        self.imports.insert(file.to_string(), found.clone());
        found
    }

    /// Every module `entry` imports statically, all the way down (not `entry` itself), in the order they are found.
    fn of(&mut self, entry: &str) -> Vec<String> {
        let mut seen = vec![entry.to_string()];
        let mut i = 0;
        while i < seen.len() && seen.len() <= MAX_PRELOADS {
            let file = seen[i].clone();
            i += 1;
            for p in self.imports_of(&file) {
                if !seen.contains(&p) {
                    seen.push(p);
                }
            }
        }
        seen.into_iter().skip(1).take(MAX_PRELOADS).collect()
    }
}

/// The specifiers of a module's static imports and re-exports (`import x from './a.js'`, `import './b.js'`,
/// `export { y } from '../c.js'`): the string after `from` or a bare `import`, never `import(`.
fn static_imports(js: &str) -> Vec<String> {
    let mut out = Vec::new();
    let b = js.as_bytes();
    for kw in ["from", "import"] {
        let mut at = 0;
        while let Some(i) = js[at..].find(kw) {
            let i = at + i;
            at = i + kw.len();
            let before_ok = i == 0
                || !(b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'_' || b[i - 1] == b'$' || b[i - 1] == b'.');
            if !before_ok {
                continue;
            }
            let after = js[at..].trim_start();
            let Some(q) = after.chars().next().filter(|c| *c == '"' || *c == '\'') else { continue };
            let Some(end) = after[1..].find(q) else { continue };
            let spec = &after[1..end + 1];
            if spec.starts_with("./") || spec.starts_with("../") || spec.starts_with('/') {
                out.push(spec.to_string());
            }
        }
    }
    out
}

/// `spec` imported from the pack file `from`, as a pack path (`None`: outside the pack).
fn resolve(from: &str, spec: &str) -> Option<String> {
    let spec = spec.split(['?', '#']).next().unwrap_or(spec);
    let mut parts: Vec<&str> = if spec.starts_with('/') {
        Vec::new()
    } else {
        let mut d: Vec<&str> = from.split('/').collect();
        d.pop();
        d
    };
    for seg in spec.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            s => parts.push(s),
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pack() -> HashMap<&'static str, &'static str> {
        HashMap::from([
            ("core/app.js", "import { a } from './a.js';\nimport './side.js';\nconst p = import('../pages/x.js');"),
            ("core/a.js", "export { b } from \"../shared/b.js\"; // import nothing from 'here'"),
            ("core/side.js", "import { a } from './a.js';"),
            ("shared/b.js", "export const b = 1; const s = 'transform';"),
            ("pages/x.js", ""),
            ("app.css", ""),
            ("boot.js", ""),
        ])
    }

    fn run(html: &str) -> String {
        let p = pack();
        let has = |x: &str| p.contains_key(x);
        let read = |x: &str| p.get(x).map(|s| Bytes::from_static(s.as_bytes()));
        rewrite(html, "abc", "", &[], &has, &read)
    }

    #[test]
    fn what_each_page_needs_beside_the_first_page_s_modules_is_named() {
        let p: HashMap<&str, &str> = HashMap::from([
            ("core/app.js", r#"import{a}from"./c-CORE.js";a();"#),
            ("core/c-CORE.js", "export const a=()=>1;"),
            ("core/c-CHART.js", r#"import{a}from"./c-CORE.js";export const c=a;"#),
            ("core/c-MAP.js", r#"import{c}from"./c-CHART.js";export const m=c;"#),
            ("pages/car.js", r#"import{m}from"../core/c-MAP.js";import"../core/c-CORE.js";import("./late.js");"#),
            ("pages/help.js", r#"import{a}from"../core/c-CORE.js";"#),
            ("pages/late.js", r#"import{c}from"../core/c-CHART.js";"#),
        ]);
        let has = |x: &str| p.contains_key(x);
        let read = |x: &str| p.get(x).map(|s| Bytes::from_static(s.as_bytes()));
        let html = r#"<head><script src="/core/app.js" type="module"></script></head>"#;
        let pages = ["pages/car.js", "pages/help.js", "pages/late.js"];
        let out = rewrite(html, "abc", "", &pages, &has, &read);
        // (car's own map chunk brings the chart one; help needs nothing the first page has not loaded)
        let meta = r#"<meta name="sentry-mate-page-files" content="MAP CHART;car 0 1;late 1">"#;
        assert!(out.contains(meta), "{out}");
        assert!(!rewrite(html, "abc", "", &[], &has, &read).contains(PAGE_FILES_META), "no bundle: no meta");
    }

    #[test]
    fn the_preloads_stand_after_the_script_not_in_it() {
        let out = run(r#"<head><script src="/core/app.js" type="module"></script></head>"#);
        let end = out.find("</script>").unwrap();
        assert!(out.find("modulepreload").unwrap() > end, "in the script they would be its text: {out}");
    }

    #[test]
    fn the_build_is_named_once_right_after_head() {
        let p = pack();
        let has = |x: &str| p.contains_key(x);
        let read = |x: &str| p.get(x).map(|s| Bytes::from_static(s.as_bytes()));
        let html =
            r#"<!doctype html><html><HEAD lang="en"><script src="/boot.js"></script></HEAD><body><header>x</header>"#;
        let out = rewrite(html, "abc", "0a1b2c3d4e5f6071", &[], &has, &read);
        let meta = r#"<meta name="sentry-mate-build" content="0a1b2c3d4e5f6071">"#;
        assert_eq!(out.matches(meta).count(), 1, "{out}");
        assert!(out.find(meta) < out.find("/_v/abc/boot.js"), "before the first script: {out}");
        assert!(!out.contains("<header>\n  <meta"), "<header> is not <head>: {out}");
        assert!(!rewrite(html, "abc", "", &[], &has, &read).contains(BUILD_META), "no build: no meta");
        assert!(!rewrite(html, "abc", "a\"><script>", &[], &has, &read).contains(BUILD_META), "only a plain word");
        // an empty page has no tag to put it before
        assert!(!rewrite("no tag at all", "abc", "abc", &[], &has, &read).contains(BUILD_META));
    }

    #[test]
    fn a_page_with_no_head_is_named_before_its_first_tag_that_is_no_doctype_comment_or_html() {
        let p = pack();
        let has = |x: &str| p.contains_key(x);
        let read = |x: &str| p.get(x).map(|s| Bytes::from_static(s.as_bytes()));
        let meta = r#"<meta name="sentry-mate-build" content="0a1b2c3d4e5f6071">"#;
        let named = |html: &str| rewrite(html, "abc", "0a1b2c3d4e5f6071", &[], &has, &read);
        let html = r#"<!doctype html><!-- a note --><HTML lang="en"><meta charset=utf-8><title>x</title><script type="module" src="/core/app.js"></script>"#;
        let out = named(html);
        assert_eq!(out.matches(meta).count(), 1, "{out}");
        assert!(out.find("<HTML").unwrap() < out.find(meta).unwrap(), "after <html>: {out}");
        assert!(out.find(meta).unwrap() < out.find("<meta charset").unwrap(), "before the first tag: {out}");
        assert!(out.find(meta).unwrap() < out.find("/_v/abc/core/app.js").unwrap(), "before the first script: {out}");
        // no <html> either, and a page of only a body
        assert_eq!(named("<p>no head</p>").matches(meta).count(), 1);
        assert!(named("<p>no head</p>").find(meta).unwrap() < named("<p>no head</p>").find("<p>").unwrap());
        // <header> and <html5> are no <html>
        assert!(named("<html5 x>").find(meta).unwrap() < named("<html5 x>").find("<html5").unwrap());
        // with a <head>, only once and after it
        let with = named("<html><head><title>x</title></head><body>");
        assert_eq!(with.matches(meta).count(), 1, "{with}");
        assert!(with.find("<head>").unwrap() < with.find(meta).unwrap(), "{with}");
        // no build: no meta
        assert!(!rewrite(html, "abc", "", &[], &has, &read).contains(BUILD_META));
    }

    #[test]
    fn pack_files_move_under_the_version_and_the_rest_stays() {
        let html = r#"<!doctype html><!-- <script src="/boot.js"> --><head><script src="/boot.js"></script>
<link rel="stylesheet" href='/app.css?x=1'><link rel="icon" href="/missing.svg"><a href="/cars/c1">car</a>
<a href="//example.org/app.css">x</a><img data-src="/app.css"></head>"#;
        let out = run(html);
        assert!(out.contains(r#"<script src="/_v/abc/boot.js">"#), "{out}");
        assert!(out.contains(r#"href='/_v/abc/app.css?x=1'"#), "{out}");
        assert!(out.contains(r#"href="/missing.svg""#), "no such file: as it was");
        assert!(out.contains(r#"href="/cars/c1""#), "a page route: as it was");
        assert!(out.contains(r#"href="//example.org/app.css""#));
        assert!(out.contains(r#"data-src="/app.css""#), "only src and href");
        assert!(out.contains(r#"<!-- <script src="/boot.js"> -->"#), "comments stay");
        assert_eq!(run(&out), out, "rewriting twice changes nothing more");
    }

    #[test]
    fn a_page_that_links_app_css_alone_gets_first_css_before_it() {
        let first = r#"<link rel="stylesheet" href="/first.css">"#;
        let app = r#"<link rel="stylesheet" href="/app.css">"#;
        let old = format!("<head><!-- {app} --><link rel=\"icon\" href=\"/x.svg\">{app}</head>");
        let new = format!("<head><!-- {app} --><link rel=\"icon\" href=\"/x.svg\">{first}{app}</head>");
        assert_eq!(link_first_css(&old), new);
        assert_eq!(link_first_css(&new), new, "once");
        let mine = r#"<link rel="stylesheet" href="/mine.css">"#;
        for other in ["<head><title>x</title></head>", "no tag", "a < b", mine] {
            assert_eq!(link_first_css(other), other);
        }
    }

    #[test]
    fn the_first_modules_are_preloaded_once_each() {
        let out = run(r#"<head><script src="/core/app.js" type="module"></script></head>"#);
        let preloads: Vec<&str> = out.match_indices("modulepreload\" href=\"").map(|(i, _)| &out[i + 21..]).collect();
        let names: Vec<&str> = preloads.iter().map(|p| &p[..p.find('"').unwrap_or(0)]).collect();
        assert_eq!(names, ["/_v/abc/core/a.js", "/_v/abc/core/side.js", "/_v/abc/shared/b.js"], "{out}");
        assert!(!out.contains("pages/x.js"), "a dynamic import loads when it is needed");
    }

    #[test]
    fn imports_resolve_inside_the_pack_only() {
        assert_eq!(resolve("core/app.js", "./a.js").as_deref(), Some("core/a.js"));
        assert_eq!(resolve("core/app.js", "../shared/b.js").as_deref(), Some("shared/b.js"));
        assert_eq!(resolve("core/app.js", "/vendor/x.mjs").as_deref(), Some("vendor/x.mjs"));
        assert_eq!(resolve("app.js", "../../x.js"), None);
    }
}
