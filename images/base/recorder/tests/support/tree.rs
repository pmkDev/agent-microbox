//! Received records in a readable form, to compare with what a script started.

use std::collections::BTreeSet;

use serde_json::Value;

/// A start's command line in one string.
pub fn line(start: &Value) -> String {
    let argv: Vec<&str> = start["argv"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a.as_str().unwrap())
        .collect();
    argv.join(" ")
}

/// Every start as `<parent> -> <command line> [<outcome>]`, with `=>` when the program took
/// over its parent's process and an empty outcome when the start has no end of its own. The
/// entrypoint's long `setpriv` command line is cut to its name; the parent `0` is the recorder.
pub fn tree(records: &[Value]) -> BTreeSet<String> {
    let of_type = |kind: &'static str| records.iter().filter(move |r| r["type"] == kind);
    let name = |start: &Value| {
        let line = line(start);
        if line.starts_with("setpriv ") {
            "setpriv".to_owned()
        } else {
            line
        }
    };
    of_type("start")
        .map(|start| {
            let ends: Vec<_> = of_type("exit")
                .filter(|e| e["start"] == start["seq"])
                .collect();
            assert!(ends.len() <= 1, "{ends:?}");
            let outcome = ends
                .first()
                .map_or(String::new(), |e| e["outcome"].to_string());
            let parent = of_type("start")
                .find(|s| s["seq"] == start["parent"])
                .map_or_else(|| start["parent"].to_string(), name);
            let how = if start["replaced"] == true {
                "=>"
            } else {
                "->"
            };
            format!("{parent} {how} {} [{outcome}]", name(start))
        })
        .collect()
}
