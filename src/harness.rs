//! harness.v1 profiles: what a harness is, declared as data instead of a
//! closed table in code. Shape: false-brain `agent-tooling/contracts/harness.v1.md`;
//! rationale and discovery rules: `agent-tooling/harness-contract.md`.
//!
//! Ohjaa reads the `instructions` facet only — which instruction file a
//! harness reads, and the named rule set (adapter) whose code answers the
//! conditional cases. The `launch`, `review` and `trace` facets are other
//! tools' data: a profile carrying them loads here unchanged.
//!
//! Discovery merges by `name`, most specific wins, sharing the paths Toimija
//! defines (one profile feeds every tool):
//!
//! 1. **Built-in** — `src/harnesses/*.yaml`, compiled in with `include_str!`.
//! 2. **Global** — `$XDG_CONFIG_HOME/toimija/harnesses/*.yaml`.
//! 3. **Repository** — `.toimija/harnesses/*.yaml`.
//!
//! A profile that fails validation fails at load, named. A harness no profile
//! names is `unknown`: ohjaa never guesses whether it reads AGENTS.md.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;

/// The schema literal every profile declares.
pub const SCHEMA: &str = "harness.v1";

/// Where a profile came from; the merge order is Builtin < Global < Repository.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Origin {
    Builtin,
    Global,
    Repository,
}

/// One harness.v1 profile. Facets other than `instructions` are ignored here.
#[derive(Debug, Clone, Deserialize)]
pub struct HarnessProfile {
    pub schema: String,
    pub name: String,
    pub display: Option<String>,
    pub instructions: Option<InstructionsFacet>,
}

/// The `instructions` facet: which instruction file the harness reads, and
/// the named rule set whose code answers the conditional cases.
#[derive(Debug, Clone, Deserialize)]
pub struct InstructionsFacet {
    /// Which file(s) the harness reads: `AGENTS.md`, `CLAUDE.md`, `both`,
    /// `none` or `unknown`.
    pub reads: String,
    /// The named rule set for a harness whose read behaviour is conditional
    /// on its options or environment (claude, codex, pi, opencode). The code
    /// stays in `repo_docs`; this names which one answers.
    #[serde(default)]
    pub adapter: Option<String>,
    /// The harness's own cap on the instruction file, when it caps one
    /// (Codex: 32768).
    #[serde(default)]
    pub max_bytes: Option<usize>,
}

#[derive(Debug, Clone)]
struct SourcedProfile {
    profile: HarnessProfile,
    #[allow(dead_code)]
    origin: Origin,
}

/// The merged profiles a command resolves harnesses against.
#[derive(Debug, Clone)]
pub struct Harnesses {
    by_name: BTreeMap<String, SourcedProfile>,
}

/// The built-in profiles, as data files compiled into the crate.
const BUILTIN: &[(&str, &str)] = &[
    ("claude", include_str!("harnesses/claude.yaml")),
    ("codex", include_str!("harnesses/codex.yaml")),
    ("gemini", include_str!("harnesses/gemini.yaml")),
    ("pi", include_str!("harnesses/pi.yaml")),
    ("opencode", include_str!("harnesses/opencode.yaml")),
    ("vibe", include_str!("harnesses/vibe.yaml")),
];

impl Harnesses {
    /// Load built-in, global and repository profiles and merge them.
    pub fn load(repo_root: Option<&Path>) -> Result<Self, String> {
        let global = global_dir();
        let repository = repo_root.map(|root| root.join(".toimija/harnesses"));
        Self::merge(global.as_deref(), repository.as_deref())
    }

    fn merge(global_dir: Option<&Path>, repository_dir: Option<&Path>) -> Result<Self, String> {
        let mut harnesses = Self {
            by_name: BTreeMap::new(),
        };
        for (name, text) in BUILTIN {
            let profile = parse_profile(text, &builtin_path(name))?;
            harnesses.insert(profile, Origin::Builtin);
        }
        if let Some(dir) = global_dir {
            harnesses.read_dir(dir, Origin::Global)?;
        }
        if let Some(dir) = repository_dir {
            harnesses.read_dir(dir, Origin::Repository)?;
        }
        Ok(harnesses)
    }

    fn read_dir(&mut self, dir: &Path, origin: Origin) -> Result<(), String> {
        let entries = match fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => {
                return Err(format!(
                    "cannot read profile directory {}: {error}",
                    dir.display()
                ))
            }
        };
        let mut files: Vec<PathBuf> = entries
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .filter(|path| {
                matches!(
                    path.extension().and_then(|extension| extension.to_str()),
                    Some("yaml" | "yml")
                )
            })
            .collect();
        files.sort();
        let mut seen: BTreeMap<String, PathBuf> = BTreeMap::new();
        for file in files {
            let text = fs::read_to_string(&file)
                .map_err(|error| format!("cannot read profile {}: {error}", file.display()))?;
            let profile = parse_profile(&text, &file)?;
            if let Some(first) = seen.get(&profile.name) {
                return Err(format!(
                    "two profiles name `{}` in one directory ({} and {}); merge by name needs one",
                    profile.name,
                    first.display(),
                    file.display()
                ));
            }
            seen.insert(profile.name.clone(), file.clone());
            self.insert(profile, origin);
        }
        Ok(())
    }

    fn insert(&mut self, profile: HarnessProfile, origin: Origin) {
        self.by_name
            .insert(profile.name.clone(), SourcedProfile { profile, origin });
    }

    /// The profile for a program, matched by basename.
    fn profile(&self, program: &str) -> Option<&HarnessProfile> {
        self.by_name
            .get(basename(program))
            .map(|sourced| &sourced.profile)
    }

    /// The display name, or the harness name when none is declared.
    pub fn display(&self, program: &str) -> Option<String> {
        self.profile(program).map(|profile| {
            profile
                .display
                .clone()
                .unwrap_or_else(|| profile.name.clone())
        })
    }

    /// The `instructions.adapter` name, which selects the code that answers
    /// the conditional cases. None when the harness has no conditional rule
    /// set (a simple `instructions.reads` answers).
    pub fn adapter(&self, program: &str) -> Option<&str> {
        self.profile(program)?
            .instructions
            .as_ref()?
            .adapter
            .as_deref()
    }

    /// The `instructions.reads` declaration, for a harness with no adapter.
    pub fn reads(&self, program: &str) -> Option<&str> {
        self.profile(program)?
            .instructions
            .as_ref()
            .map(|instructions| instructions.reads.as_str())
    }

    /// The `instructions.max_bytes` cap, when the harness caps one.
    pub fn max_bytes(&self, program: &str) -> Option<usize> {
        self.profile(program)?.instructions.as_ref()?.max_bytes
    }

    /// Built-in profiles only, no discovery: unit tests stay hermetic.
    #[cfg(test)]
    pub fn builtin() -> Self {
        Self::merge(None, None).expect("built-in profiles validate")
    }
}

/// The program's basename: profiles match by the name a CLI resolves by.
pub(crate) fn basename(program: &str) -> &str {
    Path::new(program)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(program)
}

fn builtin_path(name: &str) -> PathBuf {
    PathBuf::from(format!("built-in profile {name}"))
}

/// The global profile directory, shared with Toimija:
/// `$XDG_CONFIG_HOME/toimija/harnesses`, or `~/.config/toimija/harnesses`.
fn global_dir() -> Option<PathBuf> {
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").filter(|value| !value.is_empty()) {
        return Some(PathBuf::from(xdg).join("toimija").join("harnesses"));
    }
    std::env::var_os("HOME")
        .filter(|value| !value.is_empty())
        .map(|home| {
            PathBuf::from(home)
                .join(".config")
                .join("toimija")
                .join("harnesses")
        })
}

fn parse_profile(text: &str, path: &Path) -> Result<HarnessProfile, String> {
    let profile: HarnessProfile = serde_yaml::from_str(text)
        .map_err(|error| format!("{}: does not parse: {error}", path.display()))?;
    validate(&profile, path)?;
    Ok(profile)
}

fn validate(profile: &HarnessProfile, path: &Path) -> Result<(), String> {
    let invalid = |message: String| format!("{}: {message}", path.display());
    if profile.schema != SCHEMA {
        return Err(invalid(format!(
            "schema must be `{SCHEMA}`, got `{}`",
            profile.schema
        )));
    }
    validate_name(&profile.name).map_err(|why| invalid(why.to_string()))?;
    Ok(())
}

fn validate_name(name: &str) -> Result<(), &'static str> {
    if name.trim().is_empty() {
        return Err("name is blank: profiles merge by name");
    }
    // Profiles travel between platforms, including Windows drive-relative paths.
    let drive = matches!(name.as_bytes(), [b'a'..=b'z' | b'A'..=b'Z', b':', ..]);
    if drive || matches!(name, "." | "..") || name.contains(['/', '\\']) {
        return Err("name must be a program basename, not a path");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn built_in_instructions_match_the_former_arms() {
        let harnesses = Harnesses::builtin();
        assert_eq!(harnesses.adapter("claude"), Some("claude"));
        assert_eq!(harnesses.adapter("codex"), Some("codex"));
        assert_eq!(harnesses.adapter("pi"), Some("pi"));
        assert_eq!(harnesses.adapter("opencode"), Some("opencode"));
        assert_eq!(harnesses.adapter("gemini"), None);
        assert_eq!(harnesses.max_bytes("codex"), Some(32_768));
        assert_eq!(harnesses.display("claude"), Some("Claude Code".to_string()));
        // The built-in vibe profile declares a plain read with no adapter
        // and no cap: ohjaa answers directly rather than "unknown".
        assert_eq!(harnesses.reads("vibe"), Some("AGENTS.md"));
        assert_eq!(harnesses.adapter("vibe"), None);
        assert_eq!(harnesses.max_bytes("vibe"), None);
        assert_eq!(harnesses.display("vibe"), Some("Mistral Vibe".to_string()));
    }

    #[test]
    fn profile_names_are_program_basenames() {
        for name in [
            "bin/vibe",
            "/bin/vibe",
            "vibe/",
            ".",
            "..",
            r"bin\vibe",
            "C:vibe",
        ] {
            let text = format!("schema: harness.v1\nname: '{name}'\n");
            let error = parse_profile(&text, Path::new("agent.yaml")).unwrap_err();
            assert!(error.to_string().contains("name"), "{error}");
        }
    }

    #[test]
    fn a_profile_that_fails_validation_fails_at_load() {
        let bad = "schema: harness.v2\nname: vibe\n";
        assert!(parse_profile(bad, Path::new("bad.yaml"))
            .unwrap_err()
            .contains("schema"));
        let blank = "schema: harness.v1\nname: ''\n";
        assert!(parse_profile(blank, Path::new("blank.yaml"))
            .unwrap_err()
            .contains("name"));
    }

    /// The golden fixture of the contract, vendored from false-brain
    /// `agent-tooling/contracts/harness.v1.fixture.json`. Ohjaa's reader must
    /// load it and read its `instructions` facet: `vibe` declares a simple
    /// `reads: AGENTS.md` with no adapter, so ohjaa answers directly rather
    /// than "unknown".
    #[test]
    fn the_golden_fixture_loads_and_delivers() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("fixtures")
            .join("harness.v1.fixture.json");
        let text = fs::read_to_string(&path).unwrap();
        // Through the production reader (serde_yaml), not a JSON-only parse.
        let profile = parse_profile(&text, &path).unwrap();
        assert_eq!(profile.name, "vibe");
        let instructions = profile.instructions.as_ref().unwrap();
        assert_eq!(instructions.reads, "AGENTS.md");
        assert_eq!(instructions.adapter, None);
        assert_eq!(instructions.max_bytes, None);

        let mut harnesses = Harnesses::builtin();
        harnesses.insert(profile, Origin::Repository);
        assert_eq!(harnesses.reads("vibe"), Some("AGENTS.md"));
        assert_eq!(harnesses.adapter("vibe"), None);
    }
}
