//! `microbox key`: stores a secret in the desktop's credential store, where the source `keyring`
//! finds it, and removes it again. It stores no token of a Claude subscription. The value is typed
//! on the terminal or read from stdin, never an argument, and no error repeats an argument that can
//! be one.

use std::io::{IsTerminal, Read};

use microbox::{
    EVENT_SCHEMA_VERSION, ExitCode, HostEnv, Keyring, SecretError, SecretName, SecretValue,
    Terminal, TerminalError,
};

/// More than any HTTP header takes.
const MAX_VALUE: u64 = 64 * 1024;

#[derive(Debug)]
pub struct KeyArgs {
    action: Action,
    name: SecretName,
    json: bool,
}

#[derive(Debug)]
enum Action {
    Store { stdin: bool },
    Remove,
}

pub fn parse(mut args: impl Iterator<Item = String>) -> Result<KeyArgs, String> {
    let store = match args.next().as_deref() {
        Some("store") => true,
        Some("remove") => false,
        _ => return Err("`key` needs `store <NAME>` or `remove <NAME>`".to_owned()),
    };
    let mut name = None;
    let mut stdin = false;
    let mut json = false;
    for arg in args {
        match arg.as_str() {
            "--stdin" if store => stdin = true,
            "--json" => json = true,
            other if name.is_none() && !other.starts_with('-') => {
                name = Some(SecretName::parse(other)?);
            }
            _ => {
                return Err(
                    "`key` takes one name and the options `--json` and, for `store`, `--stdin`. \
                     The value is never an argument; if you typed it, it can now be in the \
                     history of your shell"
                        .to_owned(),
                );
            }
        }
    }
    Ok(KeyArgs {
        action: if store {
            Action::Store { stdin }
        } else {
            Action::Remove
        },
        name: name.ok_or("`key` needs the name of a secret, such as ANTHROPIC_API_KEY")?,
        json,
    })
}

pub fn run(args: KeyArgs) -> ExitCode {
    let KeyArgs { action, name, json } = args;
    let env = HostEnv::from_process();
    let keyring = Keyring::new();
    let done = match action {
        // The name first: nobody shall type a value that is refused anyway.
        Action::Store { stdin } => Keyring::check_name(&name)
            .map_err(store_error)
            .and_then(|()| read_value(&name, stdin, json))
            .and_then(|value| {
                keyring.store(&env, &name, value).map_err(|error| {
                    let no_store = matches!(error, SecretError::Keyring { .. });
                    let (code, error) = store_error(error);
                    (
                        code,
                        if no_store {
                            without_store(&name, &error)
                        } else {
                            error
                        },
                    )
                })
            }),
        Action::Remove => keyring
            .remove(&env, &name)
            .map_err(|e| (ExitCode::InternalError, e.to_string())),
    };
    if let Err((code, error)) = done {
        return crate::fail(json, code, &error);
    }
    let result = match action {
        Action::Store { .. } => "stored",
        Action::Remove => "removed",
    };
    if json {
        // A name has no character that JSON escapes.
        println!(
            "{{\"schema_version\":{EVENT_SCHEMA_VERSION},\"name\":\"{name}\",\"result\":\"{result}\"}}"
        );
    } else {
        crate::say(&format!("{name} {result}"));
        if matches!(action, Action::Store { .. }) {
            crate::say(&format!(
                "a run reads it with `--secret-source {name}=keyring`"
            ));
        }
    }
    ExitCode::Success
}

fn store_error(error: SecretError) -> (ExitCode, String) {
    let code = match error {
        SecretError::BadValue { .. } | SecretError::SubscriptionToken { .. } => ExitCode::Usage,
        _ => ExitCode::InternalError,
    };
    (code, error.to_string())
}

/// `error`, and how a run gets the value without a credential store.
fn without_store(name: &SecretName, error: &str) -> String {
    format!(
        "{error}. It works without a credential store too: `microbox claude` asks for its key in \
         each run, and so does `microbox run` with `--secret-source {name}=prompt`"
    )
}

/// The value to store: from stdin if the user says so, otherwise typed on the terminal.
fn read_value(
    name: &SecretName,
    stdin: bool,
    json: bool,
) -> Result<SecretValue, (ExitCode, String)> {
    let usage = |error: String| (ExitCode::Usage, error);
    if stdin {
        let stdin = std::io::stdin();
        if stdin.is_terminal() {
            return Err(usage(
                "`--stdin` on a terminal would show the value: leave it out to be asked".to_owned(),
            ));
        }
        let mut text = String::new();
        // The error of invalid text does not repeat it.
        stdin
            .take(MAX_VALUE + 1)
            .read_to_string(&mut text)
            .map_err(|e| usage(format!("cannot read the value from stdin: {e}")))?;
        if text.len() as u64 > MAX_VALUE {
            return Err(usage(format!(
                "the value on stdin is longer than {MAX_VALUE} bytes"
            )));
        }
        return Ok(SecretValue::new(text));
    }
    if json || crate::in_ci() {
        return Err(usage(
            "nobody is asked with `--json` or when the variable CI is set: give the value with \
             `--stdin`"
                .to_owned(),
        ));
    }
    Terminal::default()
        .ask_hidden(&format!("{name} (not shown while you type): "))
        .map_err(|e| match e {
            TerminalError::Missing(_) => usage(format!("{e}: give the value with `--stdin`")),
            _ => (ExitCode::InternalError, e.to_string()),
        })
}
