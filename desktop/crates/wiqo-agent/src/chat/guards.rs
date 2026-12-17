//! What the agent is told in words and that matters too much to rest on them, checked here before a call runs: a git command that writes or
//! publishes history is asked every time, a secret is not written into code, a call that failed twice the same way is not sent a third time, and
//! the packages an install command names are looked up (registry and OSV, `/agent/packages`) by this app, not left to the model's judgement.

use serde_json::{json, Value};

/// Lines of a shell command: what runs one after another or in a pipe, each as its words (quotes taken off).
fn segments(command: &str) -> Vec<Vec<String>> {
    let mut out = Vec::new();
    for part in command.split(['\n', ';', '|', '&']) {
        let words: Vec<String> = part
            .split_whitespace()
            .map(|word| {
                word.trim_matches(|c| c == '"' || c == '\'' || c == '(' || c == ')')
                    .to_string()
            })
            .filter(|word| !word.is_empty())
            .collect();
        if !words.is_empty() {
            out.push(words);
        }
    }
    out
}

/// The words after leading `VAR=value` assignments and `env`, `time`, `nohup`, `command`.
fn program(words: &[String]) -> &[String] {
    let mut at = 0;
    while at < words.len()
        && ((words[at].contains('=') && !words[at].starts_with('-') && !words[at].starts_with('='))
            || matches!(
                words[at].as_str(),
                "env" | "time" | "nohup" | "command" | "exec"
            ))
    {
        at += 1;
    }
    &words[at..]
}

/// A git command that makes, publishes, rewrites or throws away history (commit, push, reset --hard, branch -D, clean -f, rebase, merge…): it is
/// asked on this computer every time, in every mode, with what it does. "Git: kullanıcı istemedikçe commit, push, reset, dal silme yapma."
pub(super) fn git_history(command: &str) -> Option<String> {
    for words in segments(command) {
        let words = program(&words);
        if words.first().map(String::as_str) != Some("git") {
            continue;
        }
        // Global options before the subcommand (-C dir, -c key=value, --git-dir=…).
        let mut at = 1;
        while at < words.len() && words[at].starts_with('-') {
            at += if matches!(words[at].as_str(), "-C" | "-c") {
                2
            } else {
                1
            };
        }
        let Some(sub) = words.get(at).map(String::as_str) else {
            continue;
        };
        let rest: Vec<&str> = words[at + 1..].iter().map(String::as_str).collect();
        let has = |flag: &str| {
            rest.iter()
                .any(|word| *word == flag || word.starts_with(&format!("{flag}=")))
        };
        let what = match sub {
            "commit" | "push" | "rebase" | "merge" | "cherry-pick" | "revert" | "am"
            | "filter-branch" | "filter-repo" => {
                if sub == "merge" && (has("--abort") || has("--continue"))
                    || sub == "rebase" && has("--abort")
                {
                    None
                } else {
                    Some(sub.to_string())
                }
            }
            "reset" if has("--hard") || has("--keep") || has("--merge") => {
                Some("reset --hard".into())
            }
            "branch"
                if has("-d")
                    || has("-D")
                    || has("--delete")
                    || has("-m")
                    || has("-M")
                    || has("--move")
                    || has("-f")
                    || has("--force") =>
            {
                Some("branch (silme/yeniden adlandırma)".into())
            }
            "clean"
                if rest.iter().any(|word| {
                    word.starts_with('-') && !word.starts_with("--") && word.contains('f')
                }) || has("--force") =>
            {
                Some("clean -f".into())
            }
            "checkout" if rest.iter().any(|word| *word == "." || *word == "--") => {
                Some("checkout (değişiklikleri atar)".into())
            }
            "restore" if !has("--staged") || has("--worktree") => {
                Some("restore (değişiklikleri atar)".into())
            }
            "stash" if matches!(rest.first(), Some(&"drop") | Some(&"clear")) => {
                Some("stash drop".into())
            }
            "tag" if has("-d") || has("--delete") => Some("tag silme".into()),
            "update-ref" if has("-d") => Some("update-ref -d".into()),
            "reflog" if matches!(rest.first(), Some(&"expire") | Some(&"delete")) => {
                Some("reflog".into())
            }
            _ => None,
        };
        if let Some(what) = what {
            return Some(what);
        }
    }
    None
}

/// A secret (private key, cloud or service token) about to be written into a file that is not the project's own `.env`: refused with the way to
/// do it ("Gizli değerleri koda yazma: .env dosyası ve .env.example kullan").
pub(super) fn secret_in_change(name: &str, args: &Value) -> Option<String> {
    let text_of = |value: &Value| value.as_str().unwrap_or("").to_string();
    let changes: Vec<(String, String)> = match name {
        "write_file" => vec![(text_of(&args["path"]), text_of(&args["content"]))],
        "edit_file" => vec![(text_of(&args["path"]), text_of(&args["replace"]))],
        "apply_patch" => args["edits"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|edit| {
                let added: Vec<&str> = edit["patch"]
                    .as_str()
                    .unwrap_or("")
                    .lines()
                    .filter(|line| line.starts_with('+') && !line.starts_with("+++"))
                    .collect();
                (text_of(&edit["path"]), added.join("\n"))
            })
            .collect(),
        _ => return None,
    };
    for (path, text) in changes {
        let file = path.rsplit(['/', '\\']).next().unwrap_or("").to_lowercase();
        let env_file = file.starts_with(".env")
            && ![".example", ".sample", ".template", ".dist"]
                .iter()
                .any(|end| file.ends_with(end));
        if !env_file && wiqo_ops::contains_secret(&text) {
            return Some(format!("SECRET_IN_CODE: {path} içine gizli bir değer (anahtar, token ya da özel anahtar) yazılacaktı; yazılmadı. Değeri .env dosyasına koy (.gitignore'da olsun), kodda ortam değişkeninden oku, .env.example'a yalnız adını yaz."));
        }
    }
    None
}

/// One call by its tool and arguments, for counting the same failure.
pub(super) fn call_key(name: &str, args: &Value) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    name.hash(&mut hasher);
    // serde_json keeps object keys sorted, so the same arguments give the same text.
    args.to_string().hash(&mut hasher);
    hasher.finish()
}

/// What an install command asks for: a package from a registry, or something from outside one (a git URL, a path, an archive address).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Install {
    Registry {
        ecosystem: &'static str,
        name: String,
        version: Option<String>,
    },
    Outside(String),
}

fn exact(version: &str) -> bool {
    let core = version.trim_start_matches(['=', 'v']);
    let mut parts = core.split(['-', '+']).next().unwrap_or("").split('.');
    (1..=3).all(|_| {
        parts
            .next()
            .is_some_and(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit()))
    }) && parts.next().is_none()
}

fn outside(spec: &str) -> bool {
    spec.contains("://")
        || spec.starts_with("git+")
        || spec.starts_with("github:")
        || spec.starts_with("file:")
        || spec.starts_with("link:")
        || spec.starts_with('.')
        || spec.starts_with('/')
        || spec.starts_with('~')
        || spec.ends_with(".tgz")
        || spec.ends_with(".tar.gz")
        || spec.ends_with(".whl")
        || spec.ends_with(".zip")
        || spec.contains("@npm:")
        || spec.contains("@git")
        || spec.contains("@http")
}

fn npm_spec(spec: &str) -> Install {
    if outside(spec) {
        return Install::Outside(spec.into());
    }
    // The version's @ is any but a scope's leading one.
    let (name, version) = match spec.char_indices().skip(1).find(|(_, c)| *c == '@') {
        Some((at, _)) => (&spec[..at], Some(&spec[at + 1..])),
        None => (spec, None),
    };
    let version = version
        .filter(|v| exact(v) || v.chars().all(|c| c.is_ascii_alphabetic()))
        .map(|v| v.trim_start_matches(['=', 'v']).to_string());
    Install::Registry {
        ecosystem: "npm",
        name: name.to_lowercase(),
        version,
    }
}

fn pypi_spec(spec: &str) -> Install {
    if outside(spec) || spec == "." {
        return Install::Outside(spec.into());
    }
    let spec = spec.split(';').next().unwrap_or("").trim();
    let cut = spec
        .find(['=', '<', '>', '~', '!', '[', ' ', '@'])
        .unwrap_or(spec.len());
    let name = spec[..cut].to_string();
    let version = spec
        .find("==")
        .map(|at| spec[at + 2..].trim_start_matches('=').trim().to_string())
        .filter(|v| !v.is_empty() && !v.contains('*'));
    Install::Registry {
        ecosystem: "pypi",
        name,
        version,
    }
}

fn cargo_spec(spec: &str) -> Install {
    let (name, version) = spec
        .split_once('@')
        .map_or((spec, None), |(n, v)| (n, Some(v.to_string())));
    Install::Registry {
        ecosystem: "cargo",
        name: name.into(),
        version: version.filter(|v| exact(v)),
    }
}

/// Flags of these installers that take the next word as their value (that word is not a package).
const VALUE_FLAGS: &[&str] = &[
    "--registry",
    "--prefix",
    "-w",
    "--workspace",
    "--tag",
    "--omit",
    "--include",
    "--cache",
    "--filter",
    "-C",
    "--dir",
    "-r",
    "--requirement",
    "-c",
    "--constraint",
    "-i",
    "--index-url",
    "--extra-index-url",
    "-t",
    "--target",
    "--root",
    "-f",
    "--find-links",
    "--python",
    "-p",
    "--index",
    "--group",
    "--optional",
    "--features",
    "-F",
    "--branch",
    "--rev",
    "--rename",
    "--manifest-path",
    "--profile",
    "--vers",
    "--version",
    "--package",
];
/// Flags whose value is a package from outside a registry.
const OUTSIDE_FLAGS: &[&str] = &["-e", "--editable", "--git", "--path"];

/// The packages an install command names (npm/pnpm/yarn/bun add, npx, pip, uv, poetry, pipx, cargo add/install). A bare `npm install` (the
/// lockfile's own) names none.
pub(super) fn install_targets(command: &str) -> Vec<Install> {
    let mut found = Vec::new();
    for words in segments(command) {
        let words = program(&words);
        let Some(first) = words.first() else { continue };
        let tool = first
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(first)
            .to_lowercase();
        let tool = tool.trim_end_matches(".exe").trim_end_matches(".cmd");
        let at = |i: usize| words.get(i).map(|w| w.to_lowercase()).unwrap_or_default();
        // (ecosystem, index of the first argument, only its first package: npx-like runners)
        let shape: Option<(&str, usize, bool)> = match tool {
            "npm" | "pnpm" | "yarn" | "bun" => match at(1).as_str() {
                "install" | "i" | "add" | "in" | "isntall" => Some(("npm", 2, false)),
                "exec" | "dlx" | "x" => Some(("npm", 2, true)),
                "global" if at(2) == "add" => Some(("npm", 3, false)),
                _ => None,
            },
            "npx" | "bunx" | "pnpx" => Some(("npm", 1, true)),
            "pip" | "pip3" => (at(1) == "install").then_some(("pypi", 2, false)),
            "python" | "python3" | "py" => {
                (at(1) == "-m" && matches!(at(2).as_str(), "pip" | "pip3") && at(3) == "install")
                    .then_some(("pypi", 4, false))
            }
            "uv" => match (at(1).as_str(), at(2).as_str()) {
                ("add", _) => Some(("pypi", 2, false)),
                ("pip", "install") => Some(("pypi", 3, false)),
                ("tool", "install") | ("tool", "run") => Some(("pypi", 3, true)),
                _ => None,
            },
            "uvx" => Some(("pypi", 1, true)),
            "poetry" => (at(1) == "add").then_some(("pypi", 2, false)),
            "pipx" => matches!(at(1).as_str(), "install" | "run").then_some(("pypi", 2, true)),
            "cargo" => matches!(at(1).as_str(), "add" | "install").then_some(("cargo", 2, false)),
            _ => None,
        };
        let Some((ecosystem, start, only_first)) = shape else {
            continue;
        };
        let mut index = start;
        while index < words.len() {
            let word = &words[index];
            index += 1;
            if let Some((flag, value)) = word
                .split_once('=')
                .filter(|(flag, _)| flag.starts_with('-'))
            {
                if OUTSIDE_FLAGS.contains(&flag) {
                    found.push(Install::Outside(value.into()));
                } else if ecosystem == "npm" && flag == "--package" {
                    found.push(npm_spec(value));
                }
                continue;
            }
            if word.starts_with('-') {
                if OUTSIDE_FLAGS.contains(&word.as_str()) {
                    if let Some(value) = words.get(index) {
                        found.push(Install::Outside(value.clone()));
                    }
                    index += 1;
                } else if ecosystem == "npm" && matches!(word.as_str(), "-p" | "--package") {
                    if let Some(value) = words.get(index) {
                        found.push(npm_spec(value));
                    }
                    index += 1;
                } else if ecosystem == "cargo" && matches!(word.as_str(), "--version" | "--vers") {
                    // cargo install name --version 1.2.3: the version of the package before it.
                    if let (Some(Install::Registry { version, .. }), Some(value)) =
                        (found.last_mut(), words.get(index))
                    {
                        if exact(value) {
                            *version = Some(value.trim_start_matches(['=', 'v']).to_string());
                        }
                    }
                    index += 1;
                } else if VALUE_FLAGS.contains(&word.as_str()) {
                    index += 1;
                }
                continue;
            }
            found.push(match ecosystem {
                "npm" => npm_spec(word),
                "pypi" => pypi_spec(word),
                _ => cargo_spec(word),
            });
            if only_first {
                break;
            }
        }
    }
    found.dedup();
    found.truncate(20);
    found
}

/// The request body of `/agent/packages` for these installs (contracts/agent-tools/calls.json).
pub(super) fn packages_body(run_id: &str, installs: &[Install]) -> Value {
    let packages: Vec<Value> = installs
        .iter()
        .filter_map(|install| match install {
            Install::Registry {
                ecosystem,
                name,
                version,
            } => {
                let mut package = json!({ "ecosystem": ecosystem, "name": name });
                if let Some(version) = version {
                    package["version"] = json!(version);
                }
                Some(package)
            }
            Install::Outside(_) => None,
        })
        .collect();
    json!({ "runId": run_id, "packages": packages })
}

/// What happens to the command after the check: it runs, it is asked first with these reasons, or it is refused with them.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Gate {
    Run,
    Ask(String),
    Refuse(String),
}

/// The gate from the server's verdicts (`None`: the check could not be made, which is asked, never passed) and the installs from outside a registry.
pub(super) fn package_gate(installs: &[Install], answer: Option<&Value>) -> Gate {
    let mut ask = Vec::new();
    for install in installs {
        if let Install::Outside(spec) = install {
            ask.push(format!(
                "{spec}: paket kaydı dışından (git, adres ya da yerel yol); denetlenemedi."
            ));
        }
    }
    let registry = installs
        .iter()
        .any(|install| matches!(install, Install::Registry { .. }));
    if registry {
        let Some(packages) = answer.and_then(|answer| answer["packages"].as_array()) else {
            ask.push("Paketler denetlenemedi (sunucuya ulaşılamadı).".into());
            return Gate::Ask(ask.join("\n"));
        };
        let mut refuse = Vec::new();
        for package in packages {
            let name = format!(
                "{}{}",
                package["name"].as_str().unwrap_or("?"),
                package["version"]
                    .as_str()
                    .map(|v| format!("@{v}"))
                    .unwrap_or_default()
            );
            let reasons: Vec<&str> = package["reasons"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            let line = format!("{name}: {}", reasons.join(" "));
            match package["verdict"].as_str() {
                Some("ok") => {}
                Some("block") => refuse.push(line),
                _ => ask.push(line),
            }
        }
        if !refuse.is_empty() {
            return Gate::Refuse(format!("PACKAGE_REFUSED: kurulmadı.\n{}\nAdı ve kaynağı web aracıyla doğrula ya da başka bir paket seç.", refuse.join("\n")));
        }
    }
    if ask.is_empty() {
        Gate::Run
    } else {
        Gate::Ask(ask.join("\n"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_changing_git_commands_are_named_and_reads_are_not() {
        for (command, expected) in [
            ("git commit -m 'x'", Some("commit")),
            ("cd app && git -C . push origin main", Some("push")),
            ("git reset --hard HEAD~1", Some("reset --hard")),
            (
                "git branch -D old",
                Some("branch (silme/yeniden adlandırma)"),
            ),
            ("git clean -fd", Some("clean -f")),
            ("git checkout -- .", Some("checkout (değişiklikleri atar)")),
            ("git stash drop", Some("stash drop")),
            ("git status && git log -5 && git diff", None),
            ("git reset HEAD file.txt", None),
            ("git restore --staged file.txt", None),
            ("git merge --abort", None),
            ("git checkout -b feature", None),
            ("echo 'git push'", None),
        ] {
            assert_eq!(git_history(command).as_deref(), expected, "{command}");
        }
    }

    #[test]
    fn a_secret_goes_to_env_never_into_code() {
        let key = "sk-proj-abcdefghijklmnopqrstuvwxyz123456";
        assert!(secret_in_change(
            "write_file",
            &json!({ "path": "/p/src/api.ts", "content": format!("const key = \"{key}\";") })
        )
        .is_some());
        assert!(secret_in_change(
            "write_file",
            &json!({ "path": "/p/.env", "content": format!("OPENAI_API_KEY={key}") })
        )
        .is_none());
        assert!(secret_in_change(
            "write_file",
            &json!({ "path": "/p/.env.example", "content": format!("OPENAI_API_KEY={key}") })
        )
        .is_some());
        assert!(secret_in_change("edit_file", &json!({ "path": "/p/a.py", "find": "x", "replace": "token = 'ghp_abcdefghijklmnopqrstuvwxyz0123456789'" })).is_some());
        assert!(secret_in_change("apply_patch", &json!({ "workdir": "/p", "edits": [{ "path": "b.js", "patch": format!("@@\n-old\n+const k = '{key}'") }] })).is_some());
        assert!(secret_in_change(
            "write_file",
            &json!({ "path": "/p/a.ts", "content": "const key = process.env.OPENAI_API_KEY;" })
        )
        .is_none());
    }

    #[test]
    fn install_commands_name_their_packages() {
        let registry =
            |ecosystem: &'static str, name: &str, version: Option<&str>| Install::Registry {
                ecosystem,
                name: name.into(),
                version: version.map(Into::into),
            };
        assert_eq!(install_targets("npm install"), vec![]);
        assert_eq!(
            install_targets("npm i -D @types/node@22.1.0 react --registry https://r.example"),
            vec![
                registry("npm", "@types/node", Some("22.1.0")),
                registry("npm", "react", None)
            ]
        );
        assert_eq!(
            install_targets("pnpm add zod@^3"),
            vec![registry("npm", "zod", None)]
        );
        assert_eq!(
            install_targets("npx -y create-vite@latest app --template react"),
            vec![registry("npm", "create-vite", Some("latest"))]
        );
        assert_eq!(
            install_targets("python3 -m pip install -r req.txt 'requests[socks]==2.32.3' flask>=3"),
            vec![
                registry("pypi", "requests", Some("2.32.3")),
                registry("pypi", "flask", None)
            ]
        );
        assert_eq!(
            install_targets("pip install -e ./lib git+https://github.com/a/b"),
            vec![
                Install::Outside("./lib".into()),
                Install::Outside("git+https://github.com/a/b".into())
            ]
        );
        assert_eq!(install_targets("cargo install ripgrep --version 14.1.0 && cargo add serde@1.0.200 --features derive"), vec![registry("cargo", "ripgrep", Some("14.1.0")), registry("cargo", "serde", Some("1.0.200"))]);
        assert_eq!(
            install_targets("CI=1 npm add left-pad; uv add httpx"),
            vec![
                registry("npm", "left-pad", None),
                registry("pypi", "httpx", None)
            ]
        );
        assert_eq!(install_targets("npm run build && cargo build"), vec![]);
    }

    #[test]
    fn a_blocked_package_is_refused_a_doubtful_one_asked_and_an_unchecked_one_never_passes() {
        let installs = install_targets("npm i a b");
        let answer = |verdicts: [&str; 2]| {
            json!({ "packages": [
            { "name": "a", "version": "1.0.0", "verdict": verdicts[0], "reasons": ["r1"] }, { "name": "b", "version": "2.0.0", "verdict": verdicts[1], "reasons": ["r2"] } ] })
        };
        assert_eq!(
            package_gate(&installs, Some(&answer(["ok", "ok"]))),
            Gate::Run
        );
        assert!(
            matches!(package_gate(&installs, Some(&answer(["ok", "warn"]))), Gate::Ask(text) if text.contains("b@2.0.0: r2"))
        );
        assert!(matches!(
            package_gate(&installs, Some(&answer(["unknown", "ok"]))),
            Gate::Ask(_)
        ));
        assert!(
            matches!(package_gate(&installs, Some(&answer(["block", "warn"]))), Gate::Refuse(text) if text.contains("a@1.0.0"))
        );
        assert!(matches!(package_gate(&installs, None), Gate::Ask(_)));
        assert!(
            matches!(package_gate(&install_targets("pip install ./x"), None), Gate::Ask(text) if text.contains("./x"))
        );
    }
}
