//! Claude Code, from Anthropic's npm package for Linux x86_64.

use super::{AgentRecipe, RecipeFields, RootFile};

/// Version, checksum and size belong together: `images/claude-code-bundle.sh` raises them
/// (images/README.md, "Updating versions"). Renovate proposes the version alone, so its pull
/// request stays red until somebody has run the script.
pub const CLAUDE_CODE: AgentRecipe = AgentRecipe(RecipeFields {
    name: "claude-code",
    version: "2.1.358",
    address: "https://registry.npmjs.org/@anthropic-ai/claude-code-linux-x64/-/claude-code-linux-x64-{version}.tgz",
    sha256: "2da49c7c61ec87f27789f9f2e0cbd40b39a1dffa156f10df74c3e674cd83368a",
    size: 165_747_343,
    program: "package/claude",
    command: "claude",
    // - stream-json, which needs --verbose: Claude Code prints every step as it happens. Output is
    //   the sign of life for the idle limit; without it a long task looks idle.
    // - bypassPermissions is in the managed settings too. Here it also holds without them: a
    //   question would wait for a person who is not there.
    // - `--`: a task that starts with `-` is no option.
    args: &[
        "--print",
        "--output-format",
        "stream-json",
        "--verbose",
        "--permission-mode",
        "bypassPermissions",
        "--",
    ],
    // The same as in `images/claude/Dockerfile`, which says why. They hold even before the
    // settings are read.
    env: &[
        ("DISABLE_AUTOUPDATER", "1"),
        ("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1"),
        ("NODE_EXTRA_CA_CERTS", "/etc/ssl/certs/ca-certificates.crt"),
    ],
    // Claude Code's managed settings: they win over every other settings file.
    settings: RootFile {
        path: "/etc/claude-code/managed-settings.json",
        content: include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../images/claude/managed-settings.json"
        )),
    },
    profile: "llm-anthropic",
});
