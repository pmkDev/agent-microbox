# `cosign verify` fixtures

Output of `cosign verify --certificate-identity … --certificate-oidc-issuer … <ref>@<digest>` (cosign 2.x, keyless, JSON on stdout, human text on stderr), used by the L1 tests of `CosignVerifier` (`crates/microbox/tests/cosign_verifier.rs`). The tests run a stand-in `cosign` executable that prints these files and exits with the code `cosign` uses (0 verified, 1 refused).

| File | Case | Exit |
|---|---|---|
| `verify-ok.stdout`, `verify-ok.stderr` | signed by this repository's `images.yml` on `main` | 0 |
| `unsigned.stderr` | no signature on the image | 1 |
| `wrong-identity.stderr` | signed, but by another workflow identity | 1 |

These files follow cosign's documented output format; they were **not** recorded from a real run, because no image had been published by `images.yml` when they were written. Digests and hashes are dummies. After the first publish on `main`, replace them with verbatim recordings of `cosign verify` against the published images (and against an unsigned and a foreign-signed image); keep the dummy-digest variants only where a test needs to control the digest.
