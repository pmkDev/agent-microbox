# ADR-0015: A run can take signed images from a local store, without network

- Status: accepted with the merge of ticket #35.
- Date: 2026-12-28

## Context

Every run asks the network three times before its box starts: cosign asks Sigstore for its keys and the registry for the signature, the runtime downloads the image, and cosign downloads each toolchain bundle. The process that starts boxes therefore needs egress to a registry, its blob storage and Sigstore, although the box itself may need none. Where runs start on a host without egress, or start often, that is a wide hole or a long wait. AMP wants to close both ([issue 63](https://github.com/pmkDev/agent-microbox-platform/issues/63)).

Checking once and trusting the result later is no answer: whoever can write to such a cache could swap the image after the check (INV-02).

## Decision

- **`microbox fetch --store <dir>` fills an image store ahead of time; `microbox run --store <dir>` runs from it.** Only `fetch` needs the network. With `--store`, the agent image and the toolchains come from the store and from nowhere else. What it does not hold is refused; there is no fallback to the registry.
- **The store is not trusted.** An entry is what `cosign save` writes: the image and its signature, in a directory named after the pinned digest. Every run checks all of it again: cosign verifies the signature for the identity of INV-02, and the host compares the manifest with the pinned digest and the config and every layer with the manifest (of a toolchain, its one layer). A name or a digest that this build does not pin is never looked for.
- **The signature is checked offline, with Sigstore's keys compiled into the binary.** `cosign verify --local-image --trusted-root /dev/stdin` gets Sigstore's own `trusted_root.json` on its standard input, so no file on the host can replace it. cosign checks the image that the store's index names, so the digest in its report must be the pinned one. cosign reports that digest for a local copy since 3.1.6; an older one is refused. The same transparency log and certificate rules apply as online.
- **What boots is the run's own copy.** While the host compares the bytes, it writes them into an archive without a name in the state directory. Its index is written by the host and names only the pinned digest. A change to the store after the check reaches no box.
- **The runtime unpacks that copy into an image cache of the box's own**, below the box's runtime home, may not ask a registry (`PullPolicy::Never`), and the cache goes away with the box. The runtime's shared cache keeps unpacked file systems, which nothing can compare with the pinned digest any more.
- **`fetch` makes the checks of a run before an entry gets its place**, and moves it there in one step. So several of them can fill one store at once, and a run beside them sees a whole entry or none. An entry that no longer passes is replaced.

## Consequences

- A run on a host without network needs KVM, the runtime, `cosign` 3.1.6 or newer, `git` and a filled store, which it only reads. Whoever fills the store can be another user or another process than the one that runs boxes.
- **The keys age.** Sigstore changes its keys from time to time. The compiled-in file holds the old and the current ones, so what is pinned today keeps verifying. An image signed after such a change needs the newer file: it is raised together with the pins ([configuration](../configuration.md#sigstores-keys)). A key that Sigstore withdraws stays trusted offline until a new release. The pinned digest still decides which image boots, so a withdrawn key alone lets nobody in.
- A run reads and unpacks the whole image every time. That costs time and disk per run ([limits](../limits.md#platform-limits)) and is the price of checking on every use.
- The store only grows. An entry that no build pins any more is not used, and can be deleted at any time; a run that already has its copy goes on.
- `--dev-image` does not combine with `--store`: it has no digest and no signature that a store could keep.

## Considered

- **Checking when the store is filled and recording that:** rejected. The record is as easy to forge as the image, and INV-02 would rest on file permissions.
- **Reusing the runtime's shared image cache with `PullPolicy::Never`:** starts faster, but the cache holds unpacked file systems without a way to compare them with the digest.
- **A registry mirror on the host:** needs a service and a way to point runtime and cosign to it, and still Sigstore's keys.
- **A Sigstore library instead of cosign:** a large addition to the trusted computing base. cosign is already required.
- **Letting the caller name the key file:** then the caller's configuration would decide what counts as signed (INV-02).
