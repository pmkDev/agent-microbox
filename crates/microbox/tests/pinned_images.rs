//! L1: image references pinned by digest and the pinned-digests file (INV-02).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use microbox::{ImageRef, PinnedImages};

const HEX: &str = "0000000000000000000000000000000000000000000000000000000000000001";

#[test]
fn a_reference_pinned_by_digest_is_accepted() {
    let r = format!("ghcr.io/pmkdev/microbox-claude@sha256:{HEX}");
    let image = ImageRef::parse(&r).unwrap();
    assert_eq!(image.name(), "ghcr.io/pmkdev/microbox-claude");
    assert_eq!(image.digest(), format!("sha256:{HEX}"));
    assert_eq!(image.to_string(), r);
    assert!(ImageRef::parse(&format!("localhost:5000/microbox-base@sha256:{HEX}")).is_ok());
}

#[test]
fn references_that_are_not_pinned_by_digest_are_rejected() {
    let upper = HEX.replace('0', "A");
    for bad in [
        "ghcr.io/pmkdev/microbox-claude".to_owned(),
        "ghcr.io/pmkdev/microbox-claude:main".to_owned(),
        format!("ghcr.io/pmkdev/microbox-claude:main@sha256:{HEX}"),
        format!("ghcr.io/pmkdev/microbox-claude@sha512:{HEX}"),
        format!("ghcr.io/pmkdev/microbox-claude@sha256:{}", &HEX[1..]),
        format!("ghcr.io/pmkdev/microbox-claude@sha256:{upper}"),
        format!("ghcr.io/PmkDev/microbox-claude@sha256:{HEX}"),
        format!("--output-file=/tmp/x@sha256:{HEX}"),
        format!("ghcr.io//microbox-claude@sha256:{HEX}"),
        format!("ghcr.io/pmkdev/microbox claude@sha256:{HEX}"),
        format!("@sha256:{HEX}"),
    ] {
        assert!(ImageRef::parse(&bad).is_err(), "accepted {bad}");
    }
}

#[test]
fn the_pinned_digests_file_of_the_release_workflow_is_read_by_image_name() {
    let pinned = PinnedImages::from_json(&format!(
        r#"{{
            "commit": "94ffcff",
            "images": {{
                "microbox-base": "ghcr.io/pmkdev/microbox-base@sha256:{HEX}",
                "microbox-claude": "ghcr.io/pmkdev/microbox-claude@sha256:{HEX}"
            }}
        }}"#
    ))
    .unwrap();
    assert_eq!(
        pinned.get("microbox-claude").unwrap().to_string(),
        format!("ghcr.io/pmkdev/microbox-claude@sha256:{HEX}")
    );
    assert_eq!(
        pinned.names().collect::<Vec<_>>(),
        ["microbox-base", "microbox-claude"]
    );
    assert!(pinned.get("microbox-codex").is_none());
}

#[test]
fn a_pinned_digests_file_with_a_tag_a_foreign_name_or_unknown_keys_is_rejected() {
    for bad in [
        r#"{"commit":null,"images":{"microbox-claude":"ghcr.io/pmkdev/microbox-claude:main"}}"#
            .to_owned(),
        format!(
            r#"{{"commit":null,"images":{{"microbox-claude":"ghcr.io/evil/other@sha256:{HEX}"}}}}"#
        ),
        r#"{"commit":null,"images":{},"verify":false}"#.to_owned(),
        r#"{"commit":null}"#.to_owned(),
        "not json".to_owned(),
    ] {
        assert!(PinnedImages::from_json(&bad).is_err(), "accepted {bad}");
    }
}

#[test]
fn the_builtin_pinned_digests_file_is_valid() {
    // Empty until images.yml has published the images on main for the first time.
    PinnedImages::builtin().unwrap();
}
