# Own toolchains

microbox copies only [toolchain bundles](../images/README.md#toolchain-bundles) into a box that are pinned in its binary and signed by one identity (INV-04). A company that needs another toolchain, Java for example, builds its own microbox from a fork: with its bundles pinned and its own identity as the signer. The published release cannot be extended, and no option, variable or policy brings another bundle, an [image store](configuration.md#image-store) included ([ADR-0016](adr/0016-own-toolchains-by-own-build.md)).

The example is the company `acme`, which adds Java 21. Steps 2 to 6 were followed once, on 2026-12-28 with v0.3.0, in [a trial repository](https://github.com/pmkDev/agent-microbox-toolchain-trial). It is a copy, not a GitHub fork, and its registry path ends in the repository's name: [the change](https://github.com/pmkDev/agent-microbox-toolchain-trial/pull/1), [the pins](https://github.com/pmkDev/agent-microbox-toolchain-trial/pull/2), [the release](https://github.com/pmkDev/agent-microbox-toolchain-trial/releases/tag/v0.3.0). Java ran there in the box tests, not yet with the released binary.

## What you take on

- **You publish everything your build uses.** It accepts one signer, you. So your fork also builds the agent images and the bundles you keep from here.
- **You follow the releases.** For each one you merge it into your fork, publish and pin again ([below](#each-new-release)).
- **You follow your toolchain.** The scan runs when a bundle is built, not when it is used ([limits](limits.md#security-limits)).
- **You protect `main` of the fork.** Whoever can change it, or start `images.yml` on it, can sign a bundle for your boxes.

## What you need

- A **public** repository on GitHub with Actions on. A private one needs [GitHub Enterprise Cloud](https://docs.github.com/actions/security-for-github-actions/using-artifact-attestations/using-artifact-attestations-to-establish-provenance-for-builds), because the workflow attests what it publishes. cosign writes every signature to Sigstore's public log, with the name of the repository and the workflow.
- The right to make packages of your organization public on GHCR. Packages that need a login were not tried.
- Docker, `jq`, Python 3 and Rust on your machine.

## 1. Fork and protect

Fork this repository. On `main`, require a pull request with a review and the checks `l1`, `images`, `contract`, `run-l2` and `binary-l2`, but turn the last three on only after step 5: until then they are red. Put your reviewers into `.github/CODEOWNERS`.

`l3.yml` and `loop.yml` run a real model with your credential. Disable both workflows, or create their environment `e2e` with a required reviewer and `main` as the only deployment branch, before you store one.

## 2. Make the build yours

In a branch, replace this repository's name and registry by yours. The name must have the upper and lower case that GitHub shows; the registry is lowercase.

```sh
repository=Acme/agent-microbox
registry=ghcr.io/acme
git grep -lE 'pmkDev/agent-microbox|ghcr\.io/pmkdev' -- \
    .github/workflows crates images tests docs/architecture.md docs/configuration.md \
    ':!images/*-digests.json' |
  xargs sed -i -E "/63fdf7aeb518|refs\/tags\/v0\.1\.0/! {
    s#pmkDev/agent-microbox([^-a-zA-Z]|\$)#$repository\1#g
    s#ghcr\.io/pmkdev#$registry#g
  }"
cargo fmt --all
```

What matters in it:

| File | What |
|---|---|
| `crates/microbox/src/image.rs`, `SIGNATURE_IDENTITY` | The only signer your binary accepts |
| `.github/workflows/images.yml`, `REGISTRY`, and the image of `runtime-ca` | Where images and bundles go |
| `.github/workflows/release.yml`, `IMAGE` | Where your CLI image goes |

The two lines that the command leaves alone name an image that this repository signed. A test uses it as an example of a foreign signature.

## 3. Add the bundle

Create `images/toolchains/java-21/` with a `Dockerfile`, a `relocate.sh`, a `smoke.sh` and a `project/` with a `test.sh`. [What every bundle keeps to](../images/README.md#toolchain-bundles) is checked by the build; `python-3.13` is the smallest example to copy. All scripts are executable. Add `java-21` to both `bundle:` lists in `images.yml`.

The `Dockerfile` for Java:

```dockerfile
FROM docker.io/library/eclipse-temurin:21-jdk-noble@sha256:94b1944cddd1829ecf6adec6f7b0dd9eb8727320d91309cf053ee9429baf5630 AS build
ARG NAME=java
ARG VERSION=21.0.13.1
ADD --checksum=sha256:ce84f2447fb7a8679e58bc54a20dc2b01b37b5802e12c57eece772a6f14bf3f0 \
    https://github.com/NixOS/patchelf/releases/download/0.18.0/patchelf-0.18.0-x86_64.tar.gz /build/patchelf.tar.gz
COPY debian.sh java-21/relocate.sh /build/
RUN set -eux; \
    grep -qx "JAVA_VERSION=\"${VERSION}\"" "$JAVA_HOME/release"; \
    tar -xzf /build/patchelf.tar.gz -C /usr ./bin/patchelf; \
    bash /build/relocate.sh "/opt/microbox/toolchains/${NAME}/${VERSION}"; \
    mv "/opt/microbox/toolchains/${NAME}/${VERSION}" /bundle
FROM scratch
COPY --from=build /bundle/ /
```

Its `relocate.sh`:

```sh
#!/usr/bin/env bash
set -euo pipefail
# shellcheck source=images/toolchains/debian.sh
. "$(dirname "$0")/debian.sh"
home="$1"
mkdir -p "$(dirname "$home")"
# Moved, not copied: the image's linker cache leads to the old place.
mv "$JAVA_HOME" "$home"
# They need X11 or ALSA, which no box has.
rm "$home"/lib/lib{awt_xawt,jawt,splashscreen,jsound}.so
# The JVM is always loaded before these, so the JDK does not say where it is; the check asks.
for library in "$home"/lib/*.so; do
    if patchelf --print-needed "$library" | grep -qx libjvm.so; then
        # shellcheck disable=SC2016 # $ORIGIN is for the dynamic linker
        patchelf --set-rpath '$ORIGIN:$ORIGIN/server' "$library"
    fi
done
bring_libraries "$home" "$home/lib" "$home/bin" "$home/lib"
```

Try it before you push. The first command prints the name and version for the second:

```sh
docker build -t microbox-base:dev images/base
images/toolchains/build.sh java-21 microbox-toolchain:dev
images/toolchains/check.sh java-21 microbox-toolchain:dev java@21.0.13.1 microbox-base:dev
```

Three things that can stop you:

- **The version** becomes part of an image tag, so it cannot hold a `+`: `21.0.13.1`, not `21.0.13.1+2`.
- **A library is reported as missing.** Either the bundle has to bring it (`bring_libraries` does that for Debian and Ubuntu packages), or the program that wants it has no use in a box and goes.
- **`the SBOM does not list java`.** The scan insists that the scanner recognises the toolchain, or it would check nothing. The scanner may use another name. For Java, add this to `images/toolchains/scan.sh`, below the line that sets `name` and `version`:

  ```sh
  case "$name@$version" in
      java@21.0.13.1) name=openjdk version=21.0.13.1+2-LTS ;;
  esac
  ```

  To see the names, search the SBOM: `syft <image> -o spdx-json | jq -r '.packages[] | "\(.name) \(.versionInfo)"'`.

Run `cargo test`, then open the pull request. `l1` and `images` must be green. `contract`, `run-l2` and `binary-l2` are red: they start published images, and none is signed by you yet.

## 4. Publish

Merge. `images.yml` builds, checks, scans, signs and publishes on `main`. This was only tried with packages that every host can read without a login, so make all of them public: `microbox-base`, `microbox-claude`, and `microbox-toolchain-<name>` for each bundle. Look at each one's settings on GitHub: a new package can start out private, and making it public cannot be undone. The job `runtime-ca` fails while `microbox-base` is private; run it again afterwards. It does not notice the others.

## 5. Pin

In a second pull request, take the digests from the job summaries of that run:

- `images/image-digests.json`: the whole JSON of the job `publish`.
- `images/toolchain-digests.json`: one line from each `publish-toolchains` job, and the commit. Replace the lines of all bundles, not only of yours: the old ones are signed by this repository.
- `crates/microbox-microsandbox/tests/support/published.rs`: an entry for your bundle, and the number of entries. The box tests then run its `smoke.sh` in a real box.

```rust
    Published {
        name: "java",
        version: "21.0.13.1",
        directory: "java-21",
        program: "javac",
    },
```

The reviewer compares each digest with the job summary. Now every check must be green. Require `contract`, `run-l2` and `binary-l2` from here on.

## 6. Release and use

Push a tag `vX.Y.Z` that equals the version in `Cargo.toml` on a commit of `main`. If your fork or your clone has this repository's tag of that name, delete it there first, or nothing starts. For a release of your own in between, raise the version and add its notes, `release-notes/vX.Y.Z.md` ([how they look](../images/README.md#cli-image)). `release.yml` publishes the program as a download, signed by your workflow, and your CLI image `microbox-cli` with your pins in it, a package that must be public too if your hosts pull it without a login; [how to verify and embed it](../images/README.md#cli-image). Then:

```sh
microbox run --toolchain java@21.0.13.1 --task 'javac -version'
```

A repository asks for it in its [project policy](configuration.md#toolchains) with `[toolchains.java]`, by version and reason. With the published release, or for a version you did not pin, the same run ends with `toolchain_rejected` and lists what is available.

AMP uses the microbox that its [run image](https://github.com/pmkDev/agent-microbox-platform/blob/main/packages/amp-sandbox/Dockerfile.microvm-runner) names: replace the image, its digest and the identity of `cosign verify` there, and in the test that reads them. This was not tried.

## Each new release

Merge the release into your fork, without taking over its tag, whose name your own release needs:

```sh
git fetch --no-tags https://github.com/pmkDev/agent-microbox refs/tags/vX.Y.Z
git merge FETCH_HEAD
```

Bring it to `main` with a merge commit, the one exception from this repository's rule to squash: a squash loses the common history, and the next release conflicts where this one was already merged.

Then run the command of step 2 again, because new files can name this repository. Until your pins follow, keep your own:

- the two digest files and `published.rs` of step 5. They name what you published, not what this repository did.
- if the release brings a new Rust: its version in `.amp.toml` and the Rust image in `images/base/Dockerfile`. An L1 test wants both to be the same and pinned.
- if the release removes a bundle directory that your pins still name: the directory, and its lines in `images.yml` and `.amp.toml`. The box tests run its `smoke.sh`.

If anything under `images/` changed, `images.yml` publishes everything on the merge: pin as in step 5, and take over the new versions there. Then tag.
