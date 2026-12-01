//! The Stream Deck plugin (`ui/streamdeck/com.sentrymate.stats.sdPlugin`), built into the program and zipped as the
//! `.streamDeckPlugin` file Stream Deck installs. The same bytes every time: the files in a fixed order, stored with
//! the zip format's first day as their time ([`crate::packs::zip::write`]). A test keeps [`FILES`] the folder's
//! whole list.

/// The folder's name in the zip (Stream Deck takes the plugin's UUID from it).
pub const FOLDER: &str = "com.sentrymate.stats.sdPlugin";

/// The name the download is saved as.
pub const FILE_NAME: &str = "Sentry Mate Stats.streamDeckPlugin";

macro_rules! files {
    ($($name:literal),* $(,)?) => {
        &[$(($name, include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../ui/streamdeck/com.sentrymate.stats.sdPlugin/", $name)))),*]
    };
}

/// Every file of the plugin (its path in the folder, its bytes), sorted by path.
pub const FILES: &[(&str, &[u8])] = files![
    "bin/plugin.js",
    "images/action.png",
    "images/action@2x.png",
    "images/category.png",
    "images/category@2x.png",
    "images/key.png",
    "images/key@2x.png",
    "images/plugin.png",
    "images/plugin@2x.png",
    "images/wallconnector-action.png",
    "images/wallconnector-action@2x.png",
    "images/wallconnector-key.png",
    "images/wallconnector-key@2x.png",
    "link.js",
    "manifest.json",
    "pi.html",
    "pi.js",
    "stats.js",
];

/// The `.streamDeckPlugin` file: a zip of the folder.
pub fn zip() -> Vec<u8> {
    let files: Vec<(String, &[u8])> = FILES.iter().map(|(name, data)| (format!("{FOLDER}/{name}"), *data)).collect();
    crate::packs::zip::write(&files)
}

/// The plugin's version (its manifest's `Version`).
pub fn version() -> Option<String> {
    let (_, m) = FILES.iter().find(|(n, _)| *n == "manifest.json")?;
    let v: serde_json::Value = serde_json::from_slice(m).ok()?;
    v.get("Version").and_then(|v| v.as_str()).map(str::to_string)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    fn walk(dir: &std::path::Path, base: &std::path::Path, out: &mut Vec<String>) {
        for e in std::fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                walk(&p, base, out);
            } else {
                out.push(p.strip_prefix(base).unwrap().to_string_lossy().replace('\\', "/"));
            }
        }
    }

    #[test]
    fn every_file_of_the_folder_is_in_the_zip_and_nothing_else() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../ui/streamdeck").join(FOLDER);
        let mut on_disk = Vec::new();
        walk(&dir, &dir, &mut on_disk);
        on_disk.sort();
        let listed: Vec<String> = FILES.iter().map(|(n, _)| (*n).to_string()).collect();
        assert_eq!(listed, on_disk, "plugin.rs FILES and the folder");
    }

    #[test]
    fn the_zip_is_the_same_bytes_every_time_and_reads_back() {
        let a = zip();
        assert_eq!(a, zip());
        let back = crate::packs::zip::read(
            &a,
            crate::packs::zip::Limits { max_entries: 100, max_entry_bytes: 1 << 24, max_total_bytes: 1 << 26 },
        )
        .unwrap();
        assert_eq!(back.len(), FILES.len());
        for ((name, data), e) in FILES.iter().zip(&back) {
            assert_eq!(e.name, format!("{FOLDER}/{name}"));
            assert_eq!(&e.data[..], *data);
        }
        assert_eq!(version().as_deref(), Some("1.2.0.0"));
    }
}
