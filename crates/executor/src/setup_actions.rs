//! The setup actions wrkflw runs itself, such as `actions/setup-python`:
//! which steps are setup actions, the runtime and version each asks for,
//! including from a `*-version-file`, and the shell that installs it into
//! the job's combined image. A setup action has no step of its own to run:
//! its runtime is built into the image before the job starts.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use wrkflw_parser::workflow::Step;

use crate::action_resolver::is_git_sha;

/// The cause reported for an action wrkflw has no implementation of.
pub(crate) const NO_IMPLEMENTATION: &str = "no implementation in wrkflw";

/// What the job's image was built with, by setup action language.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct BuiltRuntimes {
    /// The `language` of each setup action whose runtime the image holds.
    pub(crate) installed: Vec<String>,
    /// The job's setup steps, by index, whose version is not what the image
    /// holds, and why. Empty inside a composite action, whose steps these
    /// indices don't name.
    pub(crate) not_built: Vec<(usize, NotBuilt)>,
    /// The runtimes the image holds, with the version and settings of each,
    /// so a setup step inside a composite action can be judged on them.
    pub(crate) runtimes: Vec<SetupRuntime>,
    /// Set for the steps of a composite action: the image was built from
    /// the job's own setup steps, which aren't these.
    pub(crate) in_composite: bool,
    /// The image is one wrkflw built with the [runner
    /// user](crate::runner_user), whose home and `CARGO_HOME` are that
    /// user's: not a bare base image, nor one mapped with `-P`.
    pub(crate) runner_user: bool,
}

/// Why a setup step's version is not in the job's image.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum NotBuilt {
    /// It isn't one wrkflw can install, such as an unknown alias, an
    /// expression it can't resolve, or a version file with none in it.
    Refused,
    /// Another setup step of the same language set the version the image
    /// holds: an image has one version of each, the job's last.
    Superseded,
    /// It has an `if:` and would replace the version an earlier setup step
    /// of the same language put in the image, which can't depend on
    /// whether it runs.
    Conditional,
    /// It asks for something besides a version that wrkflw doesn't carry
    /// out, such as setup-uv's `activate-environment`.
    UnsupportedInput,
}

impl BuiltRuntimes {
    fn has(&self, language: &str) -> bool {
        self.installed.iter().any(|l| l == language)
    }

    /// What steps of a composite action see: the image, but not the
    /// job's step indices.
    pub(crate) fn for_composite(&self) -> Self {
        BuiltRuntimes {
            installed: self.installed.clone(),
            not_built: Vec::new(),
            runtimes: self.runtimes.clone(),
            in_composite: true,
            runner_user: self.runner_user,
        }
    }
}

/// The runtimes a job's setup steps ask for, and the languages whose
/// version couldn't be used.
pub(crate) struct SetupDetection {
    pub(crate) runtimes: Vec<SetupRuntime>,
    /// The setup steps, by index, whose version the image won't hold.
    pub(crate) not_built: Vec<(usize, NotBuilt)>,
}

/// A runtime detected from a setup action step (e.g., `actions/setup-node@v3`).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct SetupRuntime {
    /// Language identifier (e.g., "node", "php", "python")
    pub(crate) language: String,
    /// Sanitized version string (e.g., "20", "8.2")
    pub(crate) version: String,
    /// Shell commands to install this runtime on an Ubuntu base image
    pub(crate) install_script: String,
    /// The step asked for a channel or a range, so what it installs changes
    /// as releases come out. Judged on the version as the step wrote it:
    /// `version` may have lost what made it float, as `3.x` becomes `3`.
    pub(crate) floating: bool,
    /// Variables the image sets for every step, as the action sets them for
    /// the rest of the job: `UV_PYTHON` for setup-uv's `python-version`.
    pub(crate) env: Vec<(String, String)>,
}

/// Whether `version`, as a `language` setup step wrote it, names a channel
/// or a range rather than a release, so what it installs changes as
/// releases come out: `latest`, `stable`, `oldstable`, `lts/*`, `3.x`,
/// `>=3.10`, `^18 || >=20`. A partial release such as `3.12` drifts only
/// by patch releases and counts as fixed, as does Node's `20`, a release
/// line of its own; Python's and Go's `3` and `1` take every minor release.
pub(crate) fn is_floating_version(language: &str, version: &str) -> bool {
    let version = version.trim().to_ascii_lowercase();
    let channel = version.chars().any(|c| c.is_ascii_alphabetic())
        && !version.chars().next().is_some_and(|c| c.is_ascii_digit());
    let major_only = matches!(language, "python" | "go")
        && !version.is_empty()
        && version.chars().all(|c| c.is_ascii_digit());
    channel
        || major_only
        || version.contains(['x', '*', '>', '<', '^', '~', '|', ' '])
        || version.ends_with("-dev")
}

/// Definition of a known setup action for runtime detection.
///
/// Used by both `detect_setup_runtimes` (to build combined images) and
/// `determine_action_image` (to select per-step images), keeping the two
/// in sync automatically.
pub(crate) struct SetupActionDef {
    /// Repository names that map to this runtime (exact match, no @version suffix).
    pub(crate) repos: &'static [&'static str],
    /// The `with:` key that specifies the version.
    pub(crate) with_key: &'static str,
    /// Default version when no `with:` key is provided.
    pub(crate) default_version: &'static str,
    /// Language identifier used in install scripts and image tags.
    pub(crate) language: &'static str,
    /// If true, fall back to the @ref from the `uses:` field when no `with:` key is set.
    /// Used by `dtolnay/rust-toolchain` which encodes the toolchain in the ref.
    pub(crate) version_from_ref: bool,
    /// The `with:` key naming a file in the repository that holds the
    /// version, such as `python-version-file`, read when `with_key` is absent.
    pub(crate) version_file_key: Option<&'static str>,
}

pub(crate) const SETUP_ACTIONS: &[SetupActionDef] = &[
    SetupActionDef {
        repos: &["actions/setup-node"],
        with_key: "node-version",
        // With no version setup-node keeps the runner's own Node.
        default_version: RUNNER_NODE_MAJOR,
        language: "node",
        version_from_ref: false,
        version_file_key: Some("node-version-file"),
    },
    SetupActionDef {
        repos: &["shivammathur/setup-php"],
        with_key: "php",
        default_version: "8.2",
        language: "php",
        version_from_ref: false,
        version_file_key: None,
    },
    SetupActionDef {
        repos: &["actions/setup-python"],
        with_key: "python-version",
        default_version: "3.11",
        language: "python",
        version_from_ref: false,
        version_file_key: Some("python-version-file"),
    },
    SetupActionDef {
        repos: &["actions/setup-go"],
        with_key: "go-version",
        default_version: "1.21",
        language: "go",
        version_from_ref: false,
        version_file_key: Some("go-version-file"),
    },
    SetupActionDef {
        repos: &["actions/setup-java"],
        with_key: "java-version",
        default_version: "17",
        language: "java",
        version_from_ref: false,
        version_file_key: None,
    },
    SetupActionDef {
        repos: &["actions/setup-dotnet"],
        with_key: "dotnet-version",
        default_version: "7.0",
        language: "dotnet",
        version_from_ref: false,
        version_file_key: None,
    },
    SetupActionDef {
        repos: &["actions-rs/toolchain", "dtolnay/rust-toolchain"],
        with_key: "toolchain",
        default_version: "stable",
        language: "rust",
        version_from_ref: true,
        version_file_key: None,
    },
    SetupActionDef {
        repos: &["astral-sh/setup-uv"],
        with_key: "version",
        default_version: "latest",
        language: "uv",
        version_from_ref: false,
        version_file_key: None,
    },
];

/// The Node.js major `actions/setup-node` installs for a semver `range`, as
/// the newest release that satisfies it: the highest major an upper bound
/// allows (a hyphen range's upper end included), the major of a caret,
/// tilde, `x` or bare version, or `current`
/// when the range has no upper bound. Of `||` alternatives the last, which
/// is the newest by convention, counts.
pub(crate) fn node_major_for_range(range: &str) -> Option<String> {
    let is_range_char = |c: char| {
        c.is_ascii_digit()
            || c == ' '
            || matches!(
                c,
                '.' | 'x' | 'X' | '*' | '^' | '~' | '<' | '>' | '=' | '|' | '-' | 'v'
            )
    };
    if !range.chars().all(is_range_char) {
        return None;
    }
    let alternative = range.rsplit("||").next()?.trim();
    let major_of = |text: &str| -> Option<u32> {
        let digits: String = text
            .trim_start_matches(|c: char| !c.is_ascii_digit())
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .collect();
        digits.parse().ok()
    };
    // A hyphen range `18 - 20` includes its upper bound, whatever its minor.
    if let Some((_, upper)) = alternative.split_once(" - ") {
        return major_of(upper).map(|m| m.to_string());
    }
    let mut lower_only = false;
    for comparator in alternative.split_whitespace() {
        if let Some(rest) = comparator.strip_prefix("<=") {
            return major_of(rest).map(|m| m.to_string());
        }
        if let Some(rest) = comparator.strip_prefix('<') {
            // `<21` and `<21.0.0` exclude 21; `<21.2` allows 21.1.
            let major = major_of(rest)?;
            let rest_digits = rest.trim_start_matches('v');
            let exact_major = rest_digits
                .split('.')
                .skip(1)
                .all(|part| part.chars().all(|c| c == '0'));
            return Some(
                if exact_major {
                    major.saturating_sub(1)
                } else {
                    major
                }
                .to_string(),
            );
        }
        if comparator.starts_with('>') {
            lower_only = true;
        }
    }
    if lower_only {
        return Some("current".to_string());
    }
    if alternative == "*" || alternative.is_empty() {
        return Some("current".to_string());
    }
    major_of(alternative).map(|m| m.to_string())
}

/// The version a `*-version-file` input names, read from `file` under `root`.
///
/// `pyproject.toml` gives the `requires-python` specifier, `package.json` the
/// major [`node_major_for_range`] picks for `volta.node` or `engines.node`,
/// `go.mod` its `go` directive, and any other file
/// (`.python-version`, `.nvmrc`, `.node-version`, `.go-version`) its first
/// line that isn't blank or a comment, without a leading `v`. The hosted
/// setup actions read the same files. `None` when the file can't be read or
/// holds no version, or lies outside `root`: the workflow may come from a
/// repository `compare` checked out, and must not read the machine's files.
pub(crate) fn version_from_file(root: &Path, file: &str) -> Option<String> {
    let text = std::fs::read_to_string(contained_path(root, file)?).ok()?;
    let name = Path::new(file)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(file);
    let first_number = |line: &str| -> Option<String> {
        let start = line.find(|c: char| c.is_ascii_digit())?;
        let number: String = line[start..]
            .chars()
            .take_while(|c| c.is_ascii_digit() || *c == '.')
            .collect();
        (!number.is_empty()).then_some(number.trim_end_matches('.').to_string())
    };
    let version = match name {
        // The whole specifier: uv resolves `>=3.10` to the newest release
        // that matches, as setup-python does, not to 3.10 itself.
        "pyproject.toml" => requires_python(&text),
        "package.json" => {
            let json: serde_json::Value = serde_json::from_str(&text).ok()?;
            let range = json
                .get("volta")
                .and_then(|v| v.get("node"))
                .or_else(|| json.get("engines").and_then(|e| e.get("node")))?;
            let range = range.as_str()?.trim();
            // A full release, as `volta.node` pins one, is installed as is,
            // like the same pin in `.nvmrc`.
            let release = range.trim_start_matches('v');
            if release.split('.').count() == 3 && is_safe_version(release) {
                Some(release.to_string())
            } else {
                node_major_for_range(range)
            }
        }
        // setup-go prefers the `toolchain` line, which names the release
        // the module is built with, to the `go` line's minimum. A go.work
        // file has the same two lines.
        "go.mod" | "go.work" => {
            let directive = |name: &str| {
                text.lines()
                    .find_map(|l| l.trim().strip_prefix(name))
                    .map(str::trim)
            };
            directive("toolchain go")
                .or_else(|| directive("go "))
                .and_then(go_version)
        }
        _ => text
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty() && !l.starts_with('#'))
            .map(|l| l.trim_start_matches('v').to_string()),
    }?;
    (!version.is_empty()).then_some(version)
}

/// Why a `uses:` step that reached the fallback did not run its action, or
/// `None` when it did its work some other way: a setup action whose runtime
/// was built into the job's image.
///
/// `built` says what the image was built with. A job `container:` is used
/// as is and a setup step inside a composite action isn't seen when the
/// image is built, so neither gets one, and a version wrkflw can't install
/// is left out. Emulation builds no image at all: the host's tools stand in.
///
/// `step_idx` is the step's index among the job's steps, which says whether
/// the image holds this step's own version. Inside a composite action it
/// names none of them, and `step` itself is judged: it ran only when the
/// image holds just the runtime it asks for.
pub(crate) fn unrun_action_cause(
    repository: &str,
    built: &BuiltRuntimes,
    container_runtime: bool,
    step_idx: usize,
    step: Option<&Step>,
) -> Option<&'static str> {
    let Some(def) = SETUP_ACTIONS.iter().find(|d| d.repos.contains(&repository)) else {
        return Some(NO_IMPLEMENTATION);
    };
    if !container_runtime {
        return Some("emulation installs no runtime, so the host's tools stand in for it");
    }
    if built.in_composite {
        return composite_setup_cause(def, built, step);
    }
    match built
        .not_built
        .iter()
        .find(|(idx, _)| *idx == step_idx)
        .map(|(_, why)| why)
    {
        Some(NotBuilt::Refused) => {
            return Some(
                "the version it asks for isn't one wrkflw can install, so it was left \
                 out of the job's image",
            )
        }
        Some(NotBuilt::Superseded) => {
            return Some(
                "the job's image holds the version another setup step of the same \
                 language asks for, as wrkflw builds one version of each into it",
            )
        }
        Some(NotBuilt::Conditional) => {
            return Some(
                "it has an `if:` and would replace the version an earlier setup step put \
                 in the job's image, which wrkflw builds before it knows whether the step runs",
            )
        }
        Some(NotBuilt::UnsupportedInput) => {
            return Some("it asks for something besides a version that wrkflw doesn't carry out")
        }
        None => {}
    }
    if built.has(def.language) {
        return None;
    }
    Some(
        "its runtime is not in the job's image, as a job container is used as is \
         and a setup step inside a composite action isn't built into it",
    )
}

/// Why a setup step inside a composite action did not run, or `None` when
/// the job's image holds just what it asks for. The image was built from
/// the job's own setup steps, so a composite step that asks for another
/// version, or for one set by an input not known until it runs, didn't
/// get it.
fn composite_setup_cause(
    def: &SetupActionDef,
    built: &BuiltRuntimes,
    step: Option<&Step>,
) -> Option<&'static str> {
    const NOT_IN_IMAGE: &str = "its runtime is not in the job's image, as a setup step inside a \
                                composite action isn't built into it";
    let (Some(built_rt), Some(step)) = (
        built.runtimes.iter().find(|rt| rt.language == def.language),
        step,
    ) else {
        return Some(NOT_IN_IMAGE);
    };
    let asked = detect_setup(std::slice::from_ref(step));
    match asked.runtimes.iter().find(|rt| rt.language == def.language) {
        Some(rt) if rt.version == built_rt.version && rt.env == built_rt.env => None,
        Some(_) => Some(
            "it asks for another version than the job's image holds, which was built from \
             the job's own setup steps",
        ),
        None => Some(
            "the version it asks for isn't one wrkflw can install, or isn't known before \
             the job runs, so the job's image doesn't hold it",
        ),
    }
}

/// The Python an `astral-sh/setup-uv` step asks for with `python-version`,
/// `None` when it asks for none, or why the step can't be done as asked:
/// inputs that change what later steps run with and that wrkflw doesn't
/// carry out leave the step not run.
fn uv_python<'a>(
    input: impl Fn(&str) -> Option<&'a String>,
) -> Result<Option<String>, (NotBuilt, String)> {
    if input("activate-environment").is_some_and(|value| value.trim() == "true") {
        return Err((
            NotBuilt::UnsupportedInput,
            "its `activate-environment` input isn't carried out by wrkflw".to_string(),
        ));
    }
    for key in ["version-file", "pyproject-file", "uv-file"] {
        if input(key).is_some() && input("version").is_none() {
            return Err((
                NotBuilt::UnsupportedInput,
                format!(
                    "its `{}` input, which sets uv's version, isn't read by wrkflw",
                    key
                ),
            ));
        }
    }
    let Some(python) = input("python-version") else {
        return Ok(None);
    };
    let python = python.trim();
    let python: String = if python.starts_with(['<', '>', '=', '!', '~']) {
        python.chars().filter(|c| !c.is_whitespace()).collect()
    } else {
        python.to_string()
    };
    if is_safe_version(&python) || is_safe_python_spec(&python) {
        Ok(Some(python))
    } else {
        Err((
            NotBuilt::Refused,
            format!(
                "its `python-version` {:?} isn't one wrkflw can install",
                python
            ),
        ))
    }
}

/// The Go release a go.mod line names: `1.22.3`, or `1.23rc1` for a
/// pre-release, without a trailing comment.
fn go_version(text: &str) -> Option<String> {
    let version: String = text
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '.')
        .collect();
    let version = version.trim_end_matches('.');
    (version.starts_with(|c: char| c.is_ascii_digit()) && is_safe_version(version))
        .then(|| version.to_string())
}

/// `file` under `root`, if it stays there once links are followed.
fn contained_path(root: &Path, file: &str) -> Option<PathBuf> {
    let relative = Path::new(file);
    if relative.is_absolute()
        || relative.components().any(|c| {
            !matches!(
                c,
                std::path::Component::Normal(_) | std::path::Component::CurDir
            )
        })
    {
        wrkflw_logging::warning(&format!(
            "Not reading version file {:?}: it must be a path inside the repository",
            file
        ));
        return None;
    }
    let root = root.canonicalize().ok()?;
    let path = root.join(relative).canonicalize().ok()?;
    if !path.starts_with(&root) {
        wrkflw_logging::warning(&format!(
            "Not reading version file {:?}: it links outside the repository",
            file
        ));
        return None;
    }
    Some(path)
}

/// The `requires-python` of `pyproject.toml`'s `[project]` table, without
/// quotes, spaces or a trailing comment.
pub(crate) fn requires_python(text: &str) -> Option<String> {
    let mut in_project = false;
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            in_project = line == "[project]";
            continue;
        }
        let Some(rest) = line.strip_prefix("requires-python") else {
            continue;
        };
        if !in_project {
            continue;
        }
        // A longer key, such as `requires-python-extra`, isn't this one.
        let Some(value) = rest.trim_start().strip_prefix('=') else {
            continue;
        };
        let value = value.trim_start();
        let quote = value.chars().next().filter(|c| matches!(c, '"' | '\''))?;
        let inner = &value[1..];
        let spec: String = inner[..inner.find(quote)?]
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        return (!spec.is_empty()).then_some(spec);
    }
    None
}

/// Check that a version string contains only safe characters (alphanumeric,
/// dots, hyphens, underscores), and can't read as a command-line option or
/// a parent directory where it lands in a command or a URL.
pub(crate) fn is_safe_version(version: &str) -> bool {
    !version.is_empty()
        && !version.starts_with('-')
        && !version.contains("..")
        && version
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_')
}

/// Whether `spec` is a PEP 440 version specifier such as `>=3.10,<4` or
/// `~=3.11`, made only of characters that are safe inside single quotes.
pub(crate) fn is_safe_python_spec(spec: &str) -> bool {
    spec.starts_with(['<', '>', '=', '!', '~'])
        && spec.chars().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, '.' | '<' | '>' | '=' | '!' | '~' | ',' | '*')
        })
}

/// The commands of the Rust toolchain a hosted runner comes with.
const RUNNER_RUST_COMMANDS: &[&str] = &["cargo", "rustup", "rustc", "rustfmt"];

/// The Rust toolchain hosted runners come with, when `steps` use it and no
/// setup action among `runtimes` installs one: rustup with `stable`, which
/// a `rustup toolchain add` or a plain `cargo test` step counts on.
///
/// A `base_image` that comes with Rust, as the `rust` images do, keeps its
/// own: the steps were written against what the image has.
pub(crate) fn runner_rust(
    steps: &[Step],
    runtimes: &[SetupRuntime],
    base_image: &str,
) -> Option<SetupRuntime> {
    let has_rust = base_image
        .rsplit('/')
        .next()
        .is_some_and(|name| name == "rust" || name.starts_with("rust:"));
    (!has_rust
        && !runtimes.iter().any(|rt| rt.language == "rust")
        && crate::script_commands::steps_run(steps, RUNNER_RUST_COMMANDS))
    .then(|| SetupRuntime {
        language: "rust".to_string(),
        version: "stable".to_string(),
        // A base that has rustup keeps its default toolchain.
        install_script: rustup_install("stable", false),
        floating: true,
        env: Vec::new(),
    })
}

/// Puts rustup on PATH, installing it with `toolchain` as its default when
/// the image has none, and with `make_default` also making `toolchain` the
/// default of a rustup the image already has.
///
/// Images such as `rust:1` already have rustup, under a `CARGO_HOME` other
/// than `~/.cargo`, so the one there is used. The installer is downloaded
/// to a file rather than piped, so a failed download fails the build, and
/// `rustup` is asked for its version before anything is linked: an image
/// built without it would be kept and reused. Its directory is linked into
/// /usr/local/bin unless it is already a system directory on PATH: linking
/// all of /usr/bin would be wrong, and linking /usr/local/bin into itself
/// fails and would stop the build.
fn rustup_install(toolchain: &str, make_default: bool) -> String {
    let make_default = if make_default {
        format!("rustup default {toolchain} && ")
    } else {
        String::new()
    };
    format!(
        "export PATH=\"${{CARGO_HOME:-$HOME/.cargo}}/bin:$PATH\" && \
         (command -v rustup >/dev/null 2>&1 || \
          (curl --proto '=https' --tlsv1.2 -sSf -o /tmp/rustup-init.sh https://sh.rustup.rs && \
           sh /tmp/rustup-init.sh -y --no-modify-path --default-toolchain {toolchain} && \
           rm -f /tmp/rustup-init.sh)) && \
         rustup --version >/dev/null 2>&1 && \
         {make_default}\
         d=\"$(dirname \"$(command -v rustup)\")\" && \
         case \"$d\" in /usr/local/bin|/usr/bin|/bin) ;; *) ln -sf \"$d\"/* /usr/local/bin/ ;; esac"
    )
}

/// A Docker engine and its CLI, for a job that runs its own.
/// `docker-buildx` and `docker-compose-v2` are packages only newer
/// releases have, so a base without them still gets the engine.
pub(crate) fn docker_engine() -> SetupRuntime {
    SetupRuntime {
        language: "docker".to_string(),
        version: "engine".to_string(),
        install_script: "apt-get update && \
             apt-get install -y --no-install-recommends docker.io iptables && \
             (apt-get install -y --no-install-recommends docker-buildx docker-compose-v2 || true)"
            .to_string(),
        floating: false,
        env: Vec::new(),
    }
}

/// Scan job steps for known setup actions and return the runtimes they configure.
///
/// If the same language appears multiple times, only the last occurrence is kept
/// (matching GitHub Actions behavior where later setup steps override earlier ones).
#[cfg(test)]
pub(crate) fn detect_setup_runtimes(steps: &[Step]) -> Vec<SetupRuntime> {
    detect_setup(steps).runtimes
}

/// [`detect_setup_runtimes`], with the languages whose version was refused.
pub(crate) fn detect_setup(steps: &[Step]) -> SetupDetection {
    let root = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    detect_setup_in(steps, &root)
}

/// [`detect_setup_runtimes`] with `*-version-file` inputs read under `root`.
#[cfg(test)]
pub(crate) fn detect_setup_runtimes_in(steps: &[Step], root: &Path) -> Vec<SetupRuntime> {
    detect_setup_in(steps, root).runtimes
}

/// [`detect_setup`] with `*-version-file` inputs read under `root`.
pub(crate) fn detect_setup_in(steps: &[Step], root: &Path) -> SetupDetection {
    let mut runtimes: Vec<SetupRuntime> = Vec::new();
    // Each runtime's step index, kept beside it.
    let mut sources: Vec<usize> = Vec::new();
    let mut not_built: Vec<(usize, NotBuilt)> = Vec::new();

    for (step_idx, step) in steps.iter().enumerate() {
        let uses = match &step.uses {
            Some(u) => u,
            None => continue,
        };

        // Split "actions/setup-node@v3" into ("actions/setup-node", Some("v3"))
        let (repo, git_ref) = match uses.split_once('@') {
            Some((r, v)) => (r, Some(v)),
            None => (uses.as_str(), None),
        };

        let def = match SETUP_ACTIONS.iter().find(|d| d.repos.contains(&repo)) {
            Some(d) => d,
            None => continue,
        };

        let with = step.with.as_ref();
        // An empty input, as an unset workflow input leaves it, is no input:
        // the hosted actions then read the version file.
        let input = |key: &str| {
            with.and_then(|w| w.get(key))
                .filter(|value| !value.trim().is_empty())
        };
        // A version file with no version in it fails the hosted action, so
        // the step is refused rather than given the default.
        let file = def.version_file_key.and_then(input);
        let from_file = match (input(def.with_key), file) {
            (None, Some(file)) => match version_from_file(root, file) {
                Some(found) => Some(found),
                None => {
                    wrkflw_logging::warning(&format!(
                        "{}: no {} version found in {}, so the step is not run",
                        uses, def.language, file
                    ));
                    not_built.push((step_idx, NotBuilt::Refused));
                    continue;
                }
            },
            _ => None,
        };
        let ver = input(def.with_key)
            .cloned()
            .or(from_file)
            .or_else(|| {
                // Some actions encode the version in the @ref (e.g., dtolnay/rust-toolchain@nightly).
                // Skip bare git SHAs — they pin the action version, not the toolchain.
                if def.version_from_ref {
                    git_ref.and_then(|r| toolchain_from_ref(repo, r))
                } else {
                    None
                }
            })
            .or_else(|| {
                // setup-python given no version reads `.python-version`.
                (def.language == "python")
                    .then(|| version_from_file(root, ".python-version"))
                    .flatten()
            })
            .unwrap_or_else(|| def.default_version.to_string());
        let ver = ver.trim().to_string();
        let floating = is_floating_version(def.language, &ver);
        // setup-python takes `>= 3.10` with spaces; the check below doesn't.
        let ver = if def.language == "python" && ver.starts_with(['<', '>', '=', '!', '~']) {
            ver.chars().filter(|c| !c.is_whitespace()).collect()
        } else {
            ver
        };

        // Normalize trailing ".x" suffix (e.g., "16.x" -> "16") so it doesn't
        // leak into install scripts for languages that don't expect it.
        let ver = if ver.ends_with(".x") {
            ver[..ver.len() - 2].to_string()
        } else {
            ver
        };

        // setup-node takes an alias such as `lts/*`, and a semver range,
        // in `node-version` and its version files, and `v20` for 20.
        let ver = if def.language == "node" {
            let ver = match ver.strip_prefix('v') {
                Some(rest) if rest.starts_with(|c: char| c.is_ascii_digit()) => rest.to_string(),
                _ => ver,
            };
            node_alias(&ver)
                .or_else(|| {
                    (!is_safe_version(&ver))
                        .then(|| node_major_for_range(&ver))
                        .flatten()
                })
                .unwrap_or(ver)
        } else {
            ver
        };
        // setup-go takes a semver range, such as `^1.22`, and installs the
        // newest release in it.
        let ver = if def.language == "go" {
            go_line_for_range(&ver).unwrap_or(ver)
        } else {
            ver
        };
        // setup-python's `graalpy-24.1` names a GraalPy release, which uv
        // can't install by: it asks for GraalPy by the Python it implements.
        let graalpy_release = def.language == "python"
            && ver
                .strip_prefix("graalpy")
                .is_some_and(|rest| !rest.trim_start_matches('-').is_empty());
        let safe = (is_safe_version(&ver)
            || (def.language == "python" && is_safe_python_spec(&ver)))
            && (def.language != "go" || go_release_known(&ver))
            && !graalpy_release;
        if !safe {
            wrkflw_logging::warning(&format!(
                "Ignoring {} with invalid version: {:?}",
                def.language, ver
            ));
            not_built.push((step_idx, NotBuilt::Refused));
            continue;
        }

        let mut rt = SetupRuntime {
            language: def.language.to_string(),
            version: ver.clone(),
            install_script: get_install_script(def.language, &ver),
            floating,
            env: Vec::new(),
        };
        if def.language == "uv" {
            match uv_python(input) {
                Ok(None) => {}
                Ok(Some(python)) => {
                    // setup-uv sets `UV_PYTHON` for the rest of the job, so
                    // `uv run` and `uv venv` use this Python, whatever
                    // `.python-version` says.
                    rt.install_script.push_str(&format!(
                        " && uv python install '{}'",
                        uv_python_request(&python)
                    ));
                    rt.floating |= is_floating_version("python", &python);
                    rt.env = vec![
                        ("UV_PYTHON".to_string(), uv_python_request(&python)),
                        (
                            "UV_PYTHON_INSTALL_DIR".to_string(),
                            UV_PYTHON_DIR.to_string(),
                        ),
                    ];
                }
                Err((reason, why)) => {
                    wrkflw_logging::warning(&format!("{}: {}, so the step is not run", uses, why));
                    not_built.push((step_idx, reason));
                    continue;
                }
            }
        }

        // Deduplicate: later setup steps override earlier ones for the same
        // language, and the earlier step's version is then not built in.
        let existing_idx = runtimes.iter().position(|r| r.language == rt.language);
        // A later step that may not run doesn't decide the image: on a run
        // where its condition is false, the job would get its version
        // instead of the earlier step's.
        if existing_idx.is_some_and(|idx| runtimes[idx].version != rt.version)
            && step.if_condition.is_some()
        {
            wrkflw_logging::warning(&format!(
                "{}: a {} setup step with an `if:` can't change the version an earlier step \
                 set up, so the step is not run",
                uses, def.language
            ));
            not_built.push((step_idx, NotBuilt::Conditional));
            continue;
        }
        if let Some(idx) = existing_idx {
            if runtimes[idx].version != rt.version {
                not_built.push((sources[idx], NotBuilt::Superseded));
            }
            runtimes[idx] = rt;
            sources[idx] = step_idx;
        } else {
            runtimes.push(rt);
            sources.push(step_idx);
        }
    }

    // uv goes in before Python, whose install uses the uv already there, so
    // the release setup-uv asks for is the one the job gets.
    if let Some(uv) = runtimes.iter().position(|rt| rt.language == "uv") {
        if let Some(python) = runtimes.iter().position(|rt| rt.language == "python") {
            if python < uv {
                let uv_runtime = runtimes.remove(uv);
                runtimes.insert(python, uv_runtime);
            }
        }
    }

    // Every Rust toolchain step's components and targets go into the image,
    // so each step's own container has them, as GitHub's runner keeps them
    // for the rest of the job. Ones set by an expression aren't known yet.
    if let Some(rust) = runtimes.iter_mut().find(|rt| rt.language == "rust") {
        let repos = SETUP_ACTIONS
            .iter()
            .find(|def| def.language == "rust")
            .map(|def| def.repos)
            .unwrap_or_default();
        let mut extras: Vec<String> = Vec::new();
        for step in steps {
            let Some(uses) = &step.uses else { continue };
            let repo = uses.split_once('@').map_or(uses.as_str(), |(r, _)| r);
            if !repos.contains(&repo) {
                continue;
            }
            let with = with_ref_defaults(uses, step.with.clone().unwrap_or_default());
            for command in rust_toolchain_extras(&with, static_input) {
                if !extras.contains(&command) {
                    extras.push(command);
                }
            }
        }
        for command in extras {
            rust.install_script.push_str(" && ");
            rust.install_script.push_str(&command);
        }
    }

    not_built.sort_by_key(|(idx, _)| *idx);
    SetupDetection {
        runtimes,
        not_built,
    }
}

/// The nodesource channel for a `node-version` alias `actions/setup-node`
/// accepts: `lts/*` and `lts/<codename>` for an LTS line, and `node`,
/// `latest` or `current` for the newest release. `None` for anything else.
pub(crate) fn node_alias(version: &str) -> Option<String> {
    let version = version.trim();
    if matches!(version, "node" | "latest" | "current") {
        return Some("current".to_string());
    }
    let codename = version.strip_prefix("lts/")?;
    // Codenames name one LTS major each; `*` means the newest LTS, which
    // nodesource serves as `lts`. An unknown one is refused, as setup-node
    // refuses it, rather than read as the newest.
    let major = match codename.to_ascii_lowercase().as_str() {
        "argon" => "4",
        "boron" => "6",
        "carbon" => "8",
        "dubnium" => "10",
        "erbium" => "12",
        "fermium" => "14",
        "gallium" => "16",
        "hydrogen" => "18",
        "iron" => "20",
        "jod" => "22",
        "*" | "latest" => "lts",
        _ => return None,
    };
    Some(major.to_string())
}

/// Return shell commands that install a language runtime on an Ubuntu base image.
pub(crate) fn get_install_script(language: &str, version: &str) -> String {
    match language {
        // A full release, as `.nvmrc` often pins one, is that release, as
        // setup-node installs it. nodesource only has each major's newest.
        "node" if is_full_release(version) => {
            format!(
                "ARCH=$(dpkg --print-architecture || echo amd64) && \
                 case \"$ARCH\" in amd64) ARCH=x64 ;; armhf) ARCH=armv7l ;; esac && \
                 curl -fsSL https://nodejs.org/dist/v{v}/node-v{v}-linux-$ARCH.tar.gz | \
                 tar -xz -C /usr/local --strip-components=1 --exclude='*.md' --exclude=LICENSE",
                v = version
            )
        }
        // A major, from nodejs.org's build of its newest release as the
        // runner's Node is: nodesource has no package of an end-of-life
        // major, such as 19, for a newer distribution, such as Ubuntu
        // 26.04. nodesource's only when nodejs.org builds nothing for this
        // machine.
        "node" => {
            // Strip .x suffix (e.g., "16.x" -> "16")
            let major = version.split('.').next().unwrap_or(version);
            if !major.is_empty() && major.bytes().all(|b| b.is_ascii_digit()) {
                format!(
                    "({}) || ({})",
                    node_tarball_install(major, NodeTarball::Replace),
                    nodesource_install(major)
                )
            } else {
                nodesource_install(major)
            }
        }
        // A runtime's install is a layer of its own, on top of the shared
        // packages' layer, which the builder may have cached weeks ago: an
        // install that takes packages refreshes the lists first, or a
        // superseded package is no longer there to fetch.
        "php" => {
            format!(
                "apt-get update && apt-get install -y software-properties-common && \
                 add-apt-repository -y ppa:ondrej/php && apt-get update && \
                 apt-get install -y php{ver}-cli php{ver}-mbstring php{ver}-xml php{ver}-curl unzip && \
                 curl -fsSL https://getcomposer.org/installer -o /tmp/composer-setup.php && \
                 php /tmp/composer-setup.php --install-dir=/usr/local/bin --filename=composer && \
                 rm -f /tmp/composer-setup.php",
                ver = version
            )
        }
        // uv installs any CPython, free-threaded or PyPy build the hosted
        // runner offers, from python-build-standalone, without a distro
        // package for it. The interpreter is linked where every image finds
        // it, and `pip` becomes a wrapper so `pip install` works as on the
        // hosted runner. uv marks its interpreters EXTERNALLY-MANAGED, so
        // PEP 668 makes pip refuse to install anything, and PyPy, which
        // ships without pip, can't even bootstrap it. setup-python's
        // interpreters carry no such marker, so it goes. The directory pip
        // installs commands into, such as `pytest` or `tox`, is linked to
        // [`PYTHON_SCRIPTS_DIR`], which the image puts first on `PATH`, as
        // setup-python does with its own. Its interpreters, `python3.10`
        // and the like, are linked one by one into [`PYTHON_LINKS_DIR`],
        // ahead of it: reached through a linked directory, Python 3.10 and
        // older look for their standard library beside the link, and fail
        // to start ("Could not find platform independent libraries").
        "python" => {
            format!(
                "{install_uv} && \
                 uv python install '{req}' && \
                 p=\"$(uv python find '{req}')\" && \
                 ln -sf \"$p\" /usr/local/bin/python && ln -sf \"$p\" /usr/local/bin/python3 && \
                 s=\"$(\"$p\" -c '{scripts}')\" && ln -sfn \"$s\" {scripts_dir} && \
                 mkdir -p {links_dir} && \
                 for f in \"$s\"/python* \"$s\"/pypy*; do [ ! -e \"$f\" ] || ln -sf \"$f\" {links_dir}/; done && \
                 \"$p\" -c '{drop_marker}' && \
                 (\"$p\" -m pip --version >/dev/null 2>&1 || \"$p\" -m ensurepip --upgrade) && \
                 printf '#!/bin/sh\\nexec /usr/local/bin/python -m pip \"$@\"\\n' > /usr/local/bin/pip && \
                 chmod +x /usr/local/bin/pip && ln -sf /usr/local/bin/pip /usr/local/bin/pip3",
                install_uv = uv_install_unless_present(),
                req = uv_python_request(version),
                drop_marker = DROP_EXTERNALLY_MANAGED,
                scripts = PRINT_SCRIPTS_DIR,
                scripts_dir = PYTHON_SCRIPTS_DIR,
                links_dir = PYTHON_LINKS_DIR,
            )
        }
        "uv" => uv_install_command(version),
        "go" => {
            format!(
                "ARCH=$(dpkg --print-architecture || echo amd64) && \
                 GO={} && test -n \"$GO\" && \
                 curl -fsSL https://go.dev/dl/${{GO}}.linux-${{ARCH}}.tar.gz | tar -C /usr/local -xz && \
                 ln -s /usr/local/go/bin/go /usr/bin/go",
                go_release(version)
            )
        }
        "java" => {
            format!(
                "apt-get update && apt-get install -y wget apt-transport-https gpg && \
                 wget -qO - https://packages.adoptium.net/artifactory/api/gpg/key/public | gpg --dearmor -o /usr/share/keyrings/adoptium.gpg && \
                 echo \"deb [signed-by=/usr/share/keyrings/adoptium.gpg] https://packages.adoptium.net/artifactory/deb $(cat /etc/os-release | grep UBUNTU_CODENAME | cut -d= -f2) main\" > /etc/apt/sources.list.d/adoptium.list && \
                 apt-get update && apt-get install -y temurin-{}-jdk",
                version
            )
        }
        "dotnet" => {
            format!(
                "apt-get update && apt-get install -y wget && \
                 wget https://dot.net/v1/dotnet-install.sh -O /tmp/dotnet-install.sh && \
                 chmod +x /tmp/dotnet-install.sh && \
                 /tmp/dotnet-install.sh --channel {} --install-dir /usr/share/dotnet && \
                 ln -s /usr/share/dotnet/dotnet /usr/bin/dotnet",
                version
            )
        }
        "rust" => rustup_install(version, true),
        _ => String::new(),
    }
}

/// The shell word for the Go release `version` names, as `actions/setup-go`
/// resolves it. A full release such as `1.22.3` is used as is. A line such
/// as `1.22`, which is what a `go.mod` says, or `1` means its newest
/// release, and `stable` the newest of all. go.dev names releases with a
/// patch number, so those are looked up when the image is built.
fn go_release(version: &str) -> String {
    if let Some(pre) = go_prerelease(version) {
        return pre;
    }
    if is_full_release(version) {
        return format!("go{}", version);
    }
    // The two supported lines, newest first, are all go.dev lists without
    // `include=all`: `oldstable` is the second. Each release repeats its
    // version in every file it lists, so repeats are dropped first.
    if version == "oldstable" {
        return r#""$(curl -fsSL 'https://go.dev/dl/?mode=json' | grep -oE '"version": *"go[0-9.]+"' | uniq | sed -n 2p | grep -oE 'go[0-9.]+')""#.to_string();
    }
    // Releases are listed newest first; a line's release candidates, such
    // as `go1.22rc1`, don't match.
    let pattern = if version == "stable" {
        r#""go[0-9]+(\.[0-9]+)*""#.to_string()
    } else {
        format!(r#""go{}(\.[0-9]+)*""#, version.replace('.', r"\."))
    };
    format!(
        r#""$(curl -fsSL 'https://go.dev/dl/?mode=json&include=all' | grep -oE '{}' | head -n 1 | tr -d '"')""#,
        pattern
    )
}

/// Whether `version` is three dot-separated numbers, such as `20.11.0`.
fn is_full_release(version: &str) -> bool {
    let parts: Vec<&str> = version.split('.').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
}

/// go.dev's name for a Go pre-release setup-go accepts, such as
/// `1.22rc1`, `1.22.0-rc.1` or `1.23beta2`.
fn go_prerelease(version: &str) -> Option<String> {
    let (line, pre) = version
        .find(['r', 'b', '-'])
        .map(|at| version.split_at(at))?;
    let line = line
        .strip_suffix(".0")
        .filter(|l| l.contains('.'))
        .unwrap_or(line);
    let pre = pre.trim_start_matches('-');
    let (kind, number) = ["rc", "beta"]
        .into_iter()
        .find_map(|kind| Some((kind, pre.strip_prefix(kind)?.trim_start_matches('.'))))?;
    let numeric = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit());
    (line.split('.').count() == 2 && line.split('.').all(numeric) && numeric(number))
        .then(|| format!("go{}{}{}", line, kind, number))
}

/// The Go version whose newest release is the newest one the semver range
/// `range` allows, as setup-go picks it: `^1.22` and `>=1.22` allow any
/// later 1.x, so `1`; `~1.22.3` allows 1.22.x, so `1.22`. `None` for a
/// version that isn't such a range, or one bounded from above, which this
/// can't honour.
fn go_line_for_range(range: &str) -> Option<String> {
    let numeric = |v: &str| {
        let parts: Vec<&str> = v.split('.').collect();
        (1..=3).contains(&parts.len())
            && parts
                .iter()
                .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
    };
    let range = range.trim();
    if let Some(v) = range
        .strip_prefix('^')
        .map(str::trim)
        .filter(|v| numeric(v))
    {
        let major = v.split('.').next()?;
        // `^0.x` allows the minor alone, as semver reads a 0 major.
        return Some(if major == "0" {
            v.split('.').take(2).collect::<Vec<_>>().join(".")
        } else {
            major.to_string()
        });
    }
    if let Some(v) = range
        .strip_prefix('~')
        .map(str::trim)
        .filter(|v| numeric(v))
    {
        return Some(v.split('.').take(2).collect::<Vec<_>>().join("."));
    }
    range
        .strip_prefix(">=")
        .map(str::trim)
        .is_some_and(numeric)
        .then(|| "stable".to_string())
}

/// Whether [`go_release`] can name the release `version` asks for. Anything
/// else is refused before the image build, where it would fail the job.
fn go_release_known(version: &str) -> bool {
    matches!(version, "stable" | "oldstable")
        || go_prerelease(version).is_some()
        || (!version.is_empty()
            && version.split('.').count() <= 3
            && version
                .split('.')
                .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit())))
}

/// Where the image keeps the interpreters uv installs for setup-python:
/// outside any home directory, so every user and every `HOME` finds them.
pub(crate) const UV_PYTHON_DIR: &str = "/opt/uv/python";

/// A link to the directory of the setup-python interpreter's scripts, where
/// `pip install` puts commands. Outside [`UV_PYTHON_DIR`], which uv reads
/// as its own.
pub(crate) const PYTHON_SCRIPTS_DIR: &str = "/opt/uv/python-bin";

/// A directory of links to each setup-python interpreter itself, such as
/// `python3.10`, put ahead of [`PYTHON_SCRIPTS_DIR`] on `PATH`, so an
/// interpreter is always reached through a link to its file.
pub(crate) const PYTHON_LINKS_DIR: &str = "/opt/uv/python-links";

/// Python that prints the scripts directory of the interpreter running it.
/// Single-quoted in the shell, so it holds none.
const PRINT_SCRIPTS_DIR: &str = "import sysconfig; print(sysconfig.get_path(\"scripts\"))";

/// Python run by the install script: deletes the PEP 668 marker of the
/// interpreter running it. Single-quoted in the shell, so it holds none.
pub(crate) const DROP_EXTERNALLY_MANAGED: &str = "import os, sysconfig; \
     f = os.path.join(sysconfig.get_path(\"stdlib\"), \"EXTERNALLY-MANAGED\"); \
     os.path.exists(f) and os.remove(f)";

/// The command that installs uv `version` (`latest` or a release such as
/// `0.9.30`) into `/usr/local/bin`, replacing one already there.
///
/// The installer is saved before it runs, and the build checks uv is there
/// after: piped into `sh`, a failed download is an empty script that
/// succeeds, and the image would be kept, without uv, under its tag.
pub(crate) fn uv_install_command(version: &str) -> String {
    let url = if version == "latest" {
        "https://astral.sh/uv/install.sh".to_string()
    } else {
        format!("https://astral.sh/uv/{}/install.sh", version)
    };
    format!(
        "(curl -LsSf {} -o /tmp/uv-install.sh && \
          env UV_INSTALL_DIR=/usr/local/bin UV_NO_MODIFY_PATH=1 sh /tmp/uv-install.sh && \
          rm -f /tmp/uv-install.sh && /usr/local/bin/uv --version)",
        url
    )
}

/// [`uv_install_command`] for `latest`, skipped when a uv is already on
/// `PATH`, such as one `astral-sh/setup-uv` installed at its own version.
pub(crate) fn uv_install_unless_present() -> String {
    format!(
        "(command -v uv >/dev/null 2>&1 || {})",
        uv_install_command("latest")
    )
}

/// `version`, as `actions/setup-python` takes it, in the form `uv python
/// install` takes: `pypy-3.11` becomes `pypy@3.11`, `3.14-dev` `3.14`,
/// `3.x` `3`, `3.14.0-alpha.1` `3.14.0a1`; `3.13t` and `3.12.4` stay as
/// they are.
pub(crate) fn uv_python_request(version: &str) -> String {
    let version = version.trim_end_matches(".x").trim_end_matches("-dev");
    // setup-python's semver pre-releases, in PEP 440's spelling.
    if let Some((release, pre)) = version.split_once('-') {
        for (word, short) in [("alpha", "a"), ("beta", "b"), ("rc", "rc")] {
            if let Some(number) = pre.strip_prefix(word).map(|n| n.trim_start_matches('.')) {
                if !number.is_empty() && number.chars().all(|c| c.is_ascii_digit()) {
                    return format!("{}{}{}", release, short, number);
                }
            }
        }
    }
    for implementation in ["pypy", "graalpy"] {
        if let Some(rest) = version.strip_prefix(implementation) {
            let rest = rest.trim_start_matches('-');
            // `pypy-3.11-v7.3.17` names the PyPy release too; uv picks it.
            let rest = rest.split('-').next().unwrap_or(rest);
            return format!("{}@{}", implementation, rest);
        }
    }
    version.to_string()
}

/// The Node.js an Ubuntu hosted runner has before any setup step: the
/// current LTS major, unless the base image already has one.
pub(crate) const RUNNER_NODE_MAJOR: &str = "22";

/// Install the runner's Node.js, unless the image already has one.
///
/// Taken from nodejs.org's own build of the major's newest release, checked
/// against its published checksum, unpacked in a directory of its own and
/// only then copied under `/usr/local`, so a download or unpack that fails
/// leaves nothing to shadow the distribution's package, and no download
/// stays in the image. The
/// distribution's package took a second `apt-get update` and four times as
/// long, on every first build of a job's image. A machine nodejs.org builds
/// nothing for, such as riscv64, gets the distribution's package as before.
///
/// The checksum comes from nodejs.org too, over the same TLS, so it catches
/// a download that was cut short or damaged, not a release someone put
/// there: its signature isn't checked. nodejs.org is trusted as far as the
/// other installs trust where they fetch from, which run a script from
/// astral.sh, sh.rustup.rs or deb.nodesource.com as root.
pub(crate) fn runner_node_install() -> String {
    format!(
        "(command -v node >/dev/null 2>&1 || ({}) || ({}))",
        node_tarball_install(RUNNER_NODE_MAJOR, NodeTarball::Fresh),
        nodesource_install(RUNNER_NODE_MAJOR),
    )
}

/// Where [`node_tarball_install`] puts Node.js.
#[derive(Clone, Copy)]
enum NodeTarball {
    /// Under a `/usr/local` with no Node in it: the runner image's own,
    /// installed only when `command -v node` finds none. Its text is part
    /// of `docker/runner.Dockerfile`, and so of the image's tag.
    Fresh,
    /// Over the runner's Node in `/usr/local`, for setup-node. The new
    /// build has to run before anything is removed, so a machine it can't
    /// run on falls back to nodesource with the runner's Node intact, and
    /// the old `npm`, `corepack` and headers go before the copy, so no
    /// file of the other major stays among the new ones.
    Replace,
}

/// Installs the newest release of Node.js `major` from nodejs.org, as
/// [`runner_node_install`] describes, failing on a machine nodejs.org builds
/// nothing for.
fn node_tarball_install(major: &str, into: NodeTarball) -> String {
    let dist = format!("https://nodejs.org/dist/latest-v{major}.x");
    let replace = match into {
        NodeTarball::Fresh => "",
        NodeTarball::Replace => {
            "node/bin/node --version >/dev/null && \
             rm -rf /usr/local/lib/node_modules/npm /usr/local/lib/node_modules/corepack \
             /usr/local/include/node && "
        }
    };
    format!(
        "dir=$(mktemp -d) && (\
         cd \"$dir\" && \
         arch=$(uname -m | sed 's/x86_64/x64/;s/aarch64/arm64/') && \
         curl -fsSLO {dist}/SHASUMS256.txt && \
         file=$(grep -o \"node-v[0-9.]*-linux-$arch\\.tar\\.gz\" SHASUMS256.txt | head -n 1) && \
         test -n \"$file\" && \
         curl -fsSLO {dist}/$file && \
         grep \" $file\\$\" SHASUMS256.txt > node.sum && sha256sum -c node.sum >/dev/null && \
         mkdir node && tar -xzf \"$file\" -C node --strip-components=1 --no-same-owner \
         --exclude='*/CHANGELOG.md' --exclude='*/LICENSE' --exclude='*/README.md' && \
         {replace}cp -a node/. /usr/local/); \
         status=$?; [ -z \"$dir\" ] || rm -rf \"$dir\"; exit $status",
    )
}

/// Installs Node.js `major` (or `lts`) from nodesource's apt repository.
/// The setup script is saved before it runs: piped into a shell, a failed
/// download is an empty script that succeeds, and apt then installs the
/// distribution's own, older Node.js without a word.
pub(crate) fn nodesource_install(major: &str) -> String {
    format!(
        "curl -fsSL https://deb.nodesource.com/setup_{major}.x -o /tmp/node-setup.sh && \
         bash /tmp/node-setup.sh && rm -f /tmp/node-setup.sh && \
         apt-get install -y nodejs && node --version"
    )
}

/// The branches of `dtolnay/rust-toolchain` named for a tool rather than a
/// toolchain: each installs nightly with these components, unless the step
/// names its own.
const RUST_TOOLCHAIN_TOOL_BRANCHES: &[(&str, &str)] =
    &[("clippy", "clippy"), ("miri", "miri, rust-src")];

/// The toolchain a Rust toolchain action's `@ref` names, if it names one.
/// `dtolnay/rust-toolchain` has a branch per toolchain (`stable`, `1.85`,
/// `nightly-2025-01-01`), and [branches per tool](RUST_TOOLCHAIN_TOOL_BRANCHES)
/// that install nightly. Its `master` and a SHA pin the action, not a
/// toolchain, as every `actions-rs/toolchain` ref does.
pub(crate) fn toolchain_from_ref(repo: &str, git_ref: &str) -> Option<String> {
    if repo != "dtolnay/rust-toolchain" || is_git_sha(git_ref) {
        return None;
    }
    if RUST_TOOLCHAIN_TOOL_BRANCHES
        .iter()
        .any(|(branch, _)| *branch == git_ref)
    {
        return Some("nightly".to_string());
    }
    match git_ref {
        "master" | "main" | "comment" => None,
        // A tag such as `v1` is the action's own version.
        r if r.strip_prefix('v').is_some_and(|rest| {
            !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit() || c == '.')
        }) =>
        {
            None
        }
        r => Some(r.to_string()),
    }
}

/// A Rust toolchain step's `with:` with the `components` its `@ref` gives,
/// as a [branch per tool](RUST_TOOLCHAIN_TOOL_BRANCHES) of
/// `dtolnay/rust-toolchain` does, unless the step names its own.
pub(crate) fn with_ref_defaults(
    uses: &str,
    mut with: HashMap<String, String>,
) -> HashMap<String, String> {
    let Some(("dtolnay/rust-toolchain", git_ref)) = uses.split_once('@') else {
        return with;
    };
    if let Some((_, components)) = RUST_TOOLCHAIN_TOOL_BRANCHES
        .iter()
        .find(|(branch, _)| *branch == git_ref)
    {
        with.entry("components".to_string())
            .or_insert_with(|| components.to_string());
    }
    with
}

/// The `rustup` commands that add what a Rust toolchain step's `components`
/// and `targets` (or `target`) inputs ask for, empty if it asks for none.
/// Names are split on commas and whitespace, as `dtolnay/rust-toolchain`
/// does. `resolve` gives an input's final value, or `None` when it can't be
/// known yet, which leaves that input out.
pub(crate) fn rust_toolchain_extras(
    with: &HashMap<String, String>,
    resolve: impl Fn(&str) -> Option<String>,
) -> Vec<String> {
    let names = |keys: &[&str]| -> Vec<String> {
        keys.iter()
            .filter_map(|key| with.get(*key))
            .filter_map(|value| resolve(value))
            .flat_map(|value| {
                value
                    .split(|c: char| c == ',' || c.is_whitespace())
                    .filter(|name| !name.is_empty())
                    .map(str::to_string)
                    .collect::<Vec<_>>()
            })
            // Names reach a shell, so anything but a plain rustup name is
            // refused, as is one rustup would read as an option.
            .filter(|name| {
                !name.starts_with('-')
                    && name
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
            })
            .collect()
    };
    let components = names(&["components"]);
    let targets = names(&["targets", "target"]);
    let mut commands = Vec::new();
    if !components.is_empty() {
        commands.push(format!("rustup component add {}", components.join(" ")));
    }
    if !targets.is_empty() {
        commands.push(format!("rustup target add {}", targets.join(" ")));
    }
    commands
}

/// An input's value when it holds no expression, so it is known before the
/// job runs and can go into the runner image.
pub(crate) fn static_input(value: &str) -> Option<String> {
    (!value.contains("${{")).then(|| value.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// setup-go takes a semver range and installs the newest release in it.
    #[test]
    fn a_go_range_installs_the_newest_release_it_allows() {
        assert_eq!(go_line_for_range("^1.22").as_deref(), Some("1"));
        assert_eq!(go_line_for_range("^1.22.3").as_deref(), Some("1"));
        assert_eq!(go_line_for_range("^0.9").as_deref(), Some("0.9"));
        assert_eq!(go_line_for_range("~1.22.3").as_deref(), Some("1.22"));
        assert_eq!(go_line_for_range(">=1.22").as_deref(), Some("stable"));
        assert_eq!(go_line_for_range(">=1.22 <1.24"), None);
        assert_eq!(go_line_for_range("1.22"), None);
        assert_eq!(go_line_for_range("^$(id)"), None);

        let with = HashMap::from([("go-version".to_string(), "^1.22".to_string())]);
        let mut step = Step::with_run("setup-go", "");
        step.run = None;
        step.uses = Some("actions/setup-go@v5".to_string());
        step.with = Some(with);
        let runtimes = detect_setup_runtimes(&[step]);
        assert_eq!(runtimes.len(), 1, "the range was refused");
        assert_eq!(runtimes[0].version, "1");
        assert!(runtimes[0].floating);
    }

    fn run_step(run: &str) -> Step {
        Step::with_run("step", run)
    }

    #[test]
    fn steps_that_use_the_runners_rust_get_it() {
        let steps = [
            run_step("rustup toolchain add nightly && rustup default nightly"),
            run_step("cargo build --verbose"),
        ];
        let rust =
            runner_rust(&steps, &[], "ubuntu:latest").expect("the steps run rustup and cargo");
        assert_eq!(
            (rust.language.as_str(), rust.version.as_str()),
            ("rust", "stable")
        );
        // `stable` moves, so the image is rebuilt as releases come out.
        assert!(rust.floating);
        assert!(
            rust.install_script.contains("sh.rustup.rs"),
            "{}",
            rust.install_script
        );
    }

    #[test]
    fn a_rust_install_that_failed_fails_the_build() {
        for script in [
            rustup_install("stable", false),
            get_install_script("rust", "1.80"),
        ] {
            // A pipe into `sh` would hide a failed download.
            assert!(!script.contains("| sh"), "{script}");
            assert!(script.contains("-o /tmp/rustup-init.sh"), "{script}");
            // Nothing is linked unless rustup is there to link.
            let check = script.find("rustup --version").expect("checks rustup");
            assert!(check < script.find("ln -sf").unwrap(), "{script}");
        }
        assert!(get_install_script("rust", "1.80").contains("rustup default 1.80"));
        // The runner's Rust leaves an image's own default toolchain alone.
        assert!(!rustup_install("stable", false).contains("rustup default"));
    }

    #[test]
    fn a_setup_actions_rust_is_the_only_one() {
        let steps = [run_step("cargo test")];
        let nightly = SetupRuntime {
            language: "rust".to_string(),
            version: "nightly".to_string(),
            install_script: String::new(),
            floating: true,
            env: Vec::new(),
        };
        assert_eq!(runner_rust(&steps, &[nightly], "ubuntu:latest"), None);
        assert_eq!(
            runner_rust(&[run_step("echo cargo")], &[], "ubuntu:latest"),
            None
        );
        // An image that comes with Rust keeps its own.
        assert_eq!(runner_rust(&steps, &[], "rust:1.80"), None);
        assert_eq!(
            runner_rust(&steps, &[], "docker.io/library/rust:latest"),
            None
        );
    }

    #[test]
    fn the_docker_engine_installs_from_fresh_package_lists() {
        let script = docker_engine().install_script;
        let refresh = script.find("apt-get update").expect("refreshes the lists");
        assert!(
            refresh < script.find("apt-get install").unwrap(),
            "{script}"
        );
        assert!(script.contains("docker.io"), "{script}");
    }
}
