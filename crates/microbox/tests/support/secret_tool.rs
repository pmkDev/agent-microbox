//! A stand-in for `secret-tool` (libsecret 0.21): the same arguments, exit codes and output as the
//! real one shows when it is not on a terminal, with a directory as the credential store. It notes
//! its arguments, its environment and what it read on stdin.

use std::path::{Path, PathBuf};

pub struct FakeSecretTool {
    dir: PathBuf,
}

impl FakeSecretTool {
    /// Writes the program and an empty, unlocked store into `dir`.
    pub fn new(dir: &Path) -> Self {
        let bin = dir.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(dir.join("store")).unwrap();
        super::write_executable(
            &bin.join("secret-tool"),
            &format!(
                r#"#!/bin/sh
cd '{dir}'
echo "$*" >> arguments
env >> environment
action=$1
shift
[ "$action" = store ] && shift
[ "$1 $2 $3" = "service microbox name" ] || {{ echo "secret-tool: must specify attributes" >&2; exit 2; }}
if [ -e no-bus ]; then
  echo 'secret-tool: Cannot autolaunch D-Bus without X11 $DISPLAY' >&2
  exit 1
fi
if [ "$action" = search ]; then
  # Without `--unlock` it asks for nothing, and a locked item shows no value.
  [ -e "store/$4" ] || exit 0
  echo '[1]'
  echo "label = microbox: $4"
  [ -e locked ] || echo "secret = $(cat "store/$4")"
  echo "attribute.name = $4" >&2
  exit 0
fi
if [ -e locked ]; then
  [ "$action" = store ] && echo "secret-tool: Cannot create an item in a locked collection" >&2
  exit 1
fi
[ -e silent ] && sleep 60
case "$action" in
  store) cat > "store/$4"; [ -e chatty ] && {{ echo "secret-tool: refused $(cat "store/$4")" >&2; exit 1; }}; exit 0 ;;
  lookup) [ -e "store/$4" ] && cat "store/$4" ;;
  clear) [ -e "store/$4" ] && rm "store/$4" ;;
esac
"#,
                dir = dir.display()
            ),
        );
        Self {
            dir: dir.to_path_buf(),
        }
    }

    /// The program itself.
    pub fn program(&self) -> PathBuf {
        self.dir.join("bin/secret-tool")
    }

    /// Makes the store behave as `state` says: `no-bus`, `locked`, `silent` (never answers) or
    /// `chatty` (repeats the value in its error).
    pub fn set(&self, state: &str) {
        std::fs::write(self.dir.join(state), "").unwrap();
    }

    pub fn put(&self, name: &str, value: &str) {
        std::fs::write(self.dir.join("store").join(name), value).unwrap();
    }

    /// What the store holds under `name`.
    pub fn stored(&self, name: &str) -> Option<String> {
        std::fs::read_to_string(self.dir.join("store").join(name)).ok()
    }

    /// The arguments of every call, one line each.
    pub fn arguments(&self) -> String {
        std::fs::read_to_string(self.dir.join("arguments")).unwrap_or_default()
    }

    /// The environment of every call.
    pub fn environment(&self) -> String {
        std::fs::read_to_string(self.dir.join("environment")).unwrap_or_default()
    }
}
