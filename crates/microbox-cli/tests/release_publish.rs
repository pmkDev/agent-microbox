//! L1 checks of `.github/scripts/release.sh` (ticket #137), which creates and publishes the
//! GitHub release: a release goes public only when it offers exactly the files the workflow made,
//! whatever an earlier attempt left behind, and a tag gets at most one. The script runs against a
//! stand-in for `gh` that keeps the releases in a directory, drafts included, as GitHub does.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::fs;
use std::process::{Command, Output};

use serde_json::{Value, json};

// Shared with the checks of the other workflows; this file needs only a part of it.
#[allow(dead_code)]
mod workflow_support;
use workflow_support::{Scratch, workspace_root};

const SCRIPT: &str = ".github/scripts/release.sh";
const TAG: &str = "v9.9.9";
const PROGRAM: &str = "the program\n";
/// `printf 'the program\n' | sha256sum`
const PROGRAM_SHA256: &str = "221dd9a75970db077b86f8a4b7a3ea9645dad8c532e27f8cae0fbd940674fa0f";
const FILES: [&str; 8] = [
    "install.ps1",
    "install.ps1.sigstore.json",
    "install.sh",
    "install.sh.sigstore.json",
    "microbox",
    "microbox.sha256",
    "microbox.sigstore.json",
    "THIRD-PARTY-LICENSES.txt",
];

/// `gh api` for the calls that a release needs. Every release is `releases/<id>.json`, the bytes
/// of an asset are `assets/<id>`. Anything else, deleting included, is an error. `faults` holds
/// what goes wrong, one per line: `<method> <path>`, or `drop|change|add <file name>` for what
/// happens to an uploaded file.
const GH: &str = r#"#!/bin/sh
set -eu
store="$GH_STORE"
[ "$1" = api ] || { echo "stand-in for gh: unknown command $1" >&2; exit 64; }
shift
method=GET accept=json input='' path='' fields='{}'
while [ "$#" -gt 0 ]; do
  case "$1" in
    --paginate) shift; continue ;;
    --method) method="$2" ;;
    --input) input="$2" ;;
    -H) case "$2" in "Accept: application/octet-stream") accept=bytes ;; esac ;;
    -f) fields="$(printf '%s' "$fields" | jq --arg k "${2%%=*}" --arg v "${2#*=}" '.[$k] = $v')" ;;
    -F)
      case "${2#*=}" in
        @*) fields="$(printf '%s' "$fields" | jq --arg k "${2%%=*}" --rawfile v "${2#*=@}" '.[$k] = $v')" ;;
        *) fields="$(printf '%s' "$fields" | jq --arg k "${2%%=*}" --argjson v "${2#*=}" '.[$k] = $v')" ;;
      esac ;;
    -*) echo "stand-in for gh: unknown option $1" >&2; exit 64 ;;
    *) path="$1"; shift; continue ;;
  esac
  shift 2
done
echo "$method $path" >> "$store/calls"
fails() { [ -f "$store/faults" ] && grep -qxF "$1" "$store/faults"; }
if fails "$method $path"; then echo "gh: HTTP 502" >&2; exit 1; fi
next() { n="$(($(cat "$store/next") + 1))"; echo "$n" > "$store/next"; }
attach() { # <release> <name> <file>
  next
  cp "$3" "$store/assets/$n"
  jq --argjson id "$n" --arg name "$2" '.assets += [{id: $id, name: $name, state: "uploaded"}]' \
    "$store/releases/$1.json" > "$store/new"
  mv "$store/new" "$store/releases/$1.json"
}
upload=https://uploads.github.com/repos/pmkDev/agent-microbox/releases
case "$method $path" in
  "GET repos/pmkDev/agent-microbox/releases?per_page=100")
    jq -s . "$store"/releases/*.json ;;
  "GET repos/pmkDev/agent-microbox/git/ref/tags/v9.9.9")
    echo '{"ref": "refs/tags/v9.9.9"}' ;;
  "POST repos/pmkDev/agent-microbox/releases")
    next
    printf '%s' "$fields" | jq --argjson id "$n" --arg upload "$upload/$n/assets{?name,label}" '
      . + {id: $id, upload_url: $upload, assets: [], html_url: "https://example.invalid/\($id)"}' \
      | tee "$store/releases/$n.json" ;;
  "POST $upload/"*"/assets?name="*)
    release="${path#"$upload/"}"; release="${release%%/*}"; name="${path#*name=}"
    cp "$input" "$store/upload"
    if fails "change $name"; then echo changed >> "$store/upload"; fi
    if ! fails "drop $name"; then attach "$release" "$name" "$store/upload"; fi
    if fails "add $name"; then attach "$release" "extra-$name" "$store/upload"; fi
    echo '{}' ;;
  "GET repos/pmkDev/agent-microbox/releases/assets/"*)
    [ "$accept" = bytes ]
    cat "$store/assets/${path##*/}" ;;
  "GET repos/pmkDev/agent-microbox/releases/"*)
    cat "$store/releases/${path##*/}.json" ;;
  "PATCH repos/pmkDev/agent-microbox/releases/"*)
    release="$store/releases/${path##*/}.json"
    jq --argjson fields "$fields" '. + $fields' "$release" > "$store/new"
    mv "$store/new" "$release"
    cat "$release" ;;
  *) echo "stand-in for gh: unknown call $method $path" >&2; exit 64 ;;
esac
"#;

/// The files that the workflow hands to the script, and a GitHub with one older release.
struct Release(Scratch);

impl Release {
    fn new() -> Release {
        let dir = Scratch::new();
        dir.program("gh", GH);
        dir.write("dist/microbox", PROGRAM);
        dir.write(
            "dist/microbox.sha256",
            &format!("{PROGRAM_SHA256}  microbox\n"),
        );
        dir.write("dist/install.ps1", "Install-Microbox\n");
        dir.write("dist/install.ps1.sigstore.json", "{\"signature\": 2}\n");
        dir.write("dist/install.sh", "#!/bin/sh\n");
        dir.write("dist/install.sh.sigstore.json", "{\"signature\": 1}\n");
        dir.write("dist/microbox.sigstore.json", "{\"signature\": true}\n");
        dir.write("dist/THIRD-PARTY-LICENSES.txt", "licences\n");
        dir.write("dist/notes.md", "## What is new\n\n- `a` \"b\"\n");
        dir.write("github/next", "100\n");
        dir.write("github/calls", "");
        fs::create_dir_all(dir.path("github/assets")).unwrap();
        let release = Release(dir);
        release.exists(1, "v9.9.8", false, &[]);
        release
    }

    /// A release or draft with the release's own files `files`, made by someone else.
    fn exists(&self, id: u32, tag: &str, draft: bool, files: &[&str]) {
        let mut assets = Vec::new();
        for (n, name) in (0u32..).zip(files) {
            let asset = id * 10 + n;
            fs::copy(
                self.0.path(&format!("dist/{name}")),
                self.0.path(&format!("github/assets/{asset}")),
            )
            .unwrap();
            assets.push(json!({"id": asset, "name": name, "state": "uploaded"}));
        }
        let release = json!({
            "id": id, "tag_name": tag, "draft": draft, "assets": assets,
            "html_url": format!("https://example.invalid/{id}"),
        });
        self.0
            .write(&format!("github/releases/{id}.json"), &release.to_string());
    }

    fn faults(&self, faults: &str) {
        self.0.write("github/faults", faults);
    }

    fn run(&self, arguments: &[&str]) -> Output {
        Command::new("sh")
            .arg(workspace_root().join(SCRIPT))
            .args(arguments)
            .current_dir(self.0.path(""))
            .env_clear()
            .env("PATH", self.0.search_path())
            .env("GH_STORE", self.0.path("github"))
            .env("GITHUB_REPOSITORY", "pmkDev/agent-microbox")
            .env("TAG", TAG)
            .env("SHA256", PROGRAM_SHA256)
            .output()
            .unwrap()
    }

    fn publish(&self) -> Output {
        self.run(&["publish", "dist"])
    }

    /// Every release of the tag by its ID, drafts included.
    fn releases(&self) -> BTreeMap<u64, Value> {
        fs::read_dir(self.0.path("github/releases"))
            .unwrap()
            .map(|entry| fs::read_to_string(entry.unwrap().path()).unwrap())
            .map(|text| serde_json::from_str::<Value>(&text).unwrap())
            .filter(|release| release["tag_name"] == TAG)
            .map(|release| (release["id"].as_u64().unwrap(), release))
            .collect()
    }

    /// The IDs of the tag's published releases.
    fn published(&self) -> Vec<u64> {
        self.releases()
            .into_iter()
            .filter(|(_, release)| release["draft"] != true)
            .map(|(id, _)| id)
            .collect()
    }

    /// What someone downloads from the release `id`: names and bytes.
    fn offers(&self, id: u64) -> BTreeMap<String, String> {
        self.releases()[&id]["assets"]
            .as_array()
            .unwrap()
            .iter()
            .map(|asset| {
                let bytes = self.0.path(&format!("github/assets/{}", asset["id"]));
                (
                    asset["name"].as_str().unwrap().to_owned(),
                    fs::read_to_string(bytes).unwrap(),
                )
            })
            .collect()
    }

    fn made(&self) -> BTreeMap<String, String> {
        FILES
            .iter()
            .map(|name| {
                let bytes = fs::read_to_string(self.0.path(&format!("dist/{name}"))).unwrap();
                ((*name).to_owned(), bytes)
            })
            .collect()
    }

    /// The calls that change something on GitHub.
    fn changes(&self) -> Vec<String> {
        fs::read_to_string(self.0.path("github/calls"))
            .unwrap()
            .lines()
            .filter(|call| !call.starts_with("GET "))
            .map(str::to_owned)
            .collect()
    }
}

fn assert_done(done: &Output) {
    assert!(done.status.success(), "{done:?}");
}

/// Fails, and says why with `reason`.
fn assert_stopped(done: &Output, reason: &str) {
    assert!(!done.status.success(), "{done:?}");
    let said = [done.stdout.as_slice(), done.stderr.as_slice()].concat();
    let said = String::from_utf8_lossy(&said);
    assert!(said.contains(reason), "{reason}: {said}");
}

#[test]
fn a_release_offers_exactly_the_files_that_were_made() {
    let release = Release::new();
    assert_done(&release.run(&["check"]));
    assert!(release.changes().is_empty());
    assert_done(&release.publish());

    let published = release.published();
    let [id] = published[..] else {
        panic!("{published:?}")
    };
    assert_eq!(release.offers(id), release.made());
    let page = &release.releases()[&id];
    assert_eq!(page["name"], "microbox v9.9.9");
    assert_eq!(page["body"], "## What is new\n\n- `a` \"b\"\n");
}

/// The draft of an earlier attempt has the same tag. It is not the one that goes public.
#[test]
fn a_leftover_draft_without_the_signature_stays_a_draft() {
    let release = Release::new();
    let unsigned = ["microbox", "microbox.sha256", "THIRD-PARTY-LICENSES.txt"];
    release.exists(2, TAG, true, &unsigned);
    release.exists(900, TAG, true, &unsigned);
    let before = release.releases();

    let done = release.publish();

    assert_done(&done);
    let published = release.published();
    let [id] = published[..] else {
        panic!("{published:?}")
    };
    assert_eq!(release.offers(id), release.made());
    for left in [2, 900] {
        assert_eq!(release.releases()[&left], before[&left]);
        let said = String::from_utf8_lossy(&done.stdout);
        let link = format!("https://example.invalid/{left}");
        assert!(said.contains(&link), "names the leftover {link}: {said}");
    }
}

#[test]
fn a_failed_upload_publishes_nothing_and_the_next_attempt_publishes_all() {
    for file in FILES {
        let release = Release::new();
        // The first draft gets the ID 101.
        release.faults(&format!(
            "POST https://uploads.github.com/repos/pmkDev/agent-microbox/releases/101/assets?name={file}\n"
        ));
        assert_stopped(&release.publish(), "https://example.invalid/101");
        assert!(release.published().is_empty(), "{file}");

        assert_done(&release.publish());
        let published = release.published();
        let [id] = published[..] else {
            panic!("{file}: {published:?}")
        };
        assert_ne!(id, 101);
        assert_eq!(release.offers(id), release.made(), "{file}");
    }
}

#[test]
fn a_tag_that_has_a_published_release_gets_no_other() {
    let release = Release::new();
    release.exists(2, TAG, false, &["THIRD-PARTY-LICENSES.txt"]);
    release.exists(3, TAG, true, &FILES);
    let before = release.releases();

    for arguments in [&["check"][..], &["publish", "dist"]] {
        assert_stopped(&release.run(arguments), "https://example.invalid/2");
    }

    assert!(release.changes().is_empty(), "{:?}", release.changes());
    assert_eq!(release.releases(), before);
}

#[test]
fn a_draft_with_a_missing_changed_or_extra_file_is_not_published() {
    for file in FILES {
        for fault in ["drop", "change", "add"] {
            let release = Release::new();
            release.faults(&format!("{fault} {file}\n"));
            let done = release.publish();
            assert_stopped(&done, "https://example.invalid/101");
            assert!(release.published().is_empty(), "{fault} {file}");
        }
    }
}

#[test]
fn files_that_are_not_what_build_made_reach_no_draft() {
    for file in FILES.into_iter().chain(["notes.md"]) {
        let release = Release::new();
        fs::remove_file(release.0.path(&format!("dist/{file}"))).unwrap();
        assert_stopped(&release.publish(), file);
        assert!(release.changes().is_empty(), "{file}");
    }
    let release = Release::new();
    release.0.write("dist/microbox", "another program\n");
    assert_stopped(&release.publish(), "microbox");
    assert!(release.changes().is_empty());
}

/// An error is not taken for "there is no release" or "the tag is there".
#[test]
fn without_an_answer_from_github_nothing_is_published() {
    let releases = "GET repos/pmkDev/agent-microbox/releases?per_page=100";
    let tag = "GET repos/pmkDev/agent-microbox/git/ref/tags/v9.9.9";
    let publish = "PATCH repos/pmkDev/agent-microbox/releases/101";
    for (fault, arguments) in [
        (releases, &["check"][..]),
        (releases, &["publish", "dist"]),
        (tag, &["publish", "dist"]),
    ] {
        let release = Release::new();
        release.faults(&format!("{fault}\n"));
        assert_stopped(&release.run(arguments), "HTTP 502");
        assert!(release.changes().is_empty(), "{fault}");
    }
    let release = Release::new();
    release.faults(&format!("{publish}\n"));
    assert_stopped(&release.publish(), "https://example.invalid/101");
    assert!(release.published().is_empty());
}
