//! Which language server handles a file, and where to find it.
use crate::Result;
use crate::lsp::{plain, real, relative};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::{env, fs};

#[derive(Clone, Debug, PartialEq)]
pub struct Spec {
    pub name: String,
    pub command: Vec<String>,
    /// Extension and LSP language identifier.
    pub languages: Vec<(String, String)>,
    /// Files that mark the directory to start the server in.
    pub roots: Vec<String>,
    pub options: Value,
    /// The server only answers for files opened by the client.
    pub opens: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Resolved {
    pub spec: Spec,
    pub program: PathBuf,
    pub language: String,
    pub root: PathBuf,
}

const SCRIPT: &str = "ts:typescript mts:typescript cts:typescript tsx:typescriptreact js:javascript mjs:javascript cjs:javascript jsx:javascriptreact";

// The first installed server for an extension wins.
fn builtin() -> Vec<Spec> {
    let s = |command: &str, languages: &str, roots: &str, options: Value| {
        let words = |s: &str| s.split_whitespace().map(str::to_owned).collect::<Vec<_>>();
        let command = words(command);
        Spec {
            name: command[0].clone(),
            languages: words(languages)
                .iter()
                .map(|w| {
                    let (ext, id) = w.split_once(':').unwrap_or((w, w));
                    (ext.to_owned(), id.to_owned())
                })
                .collect(),
            roots: words(roots),
            opens: !matches!(command[0].as_str(), "gopls" | "rust-analyzer"),
            command,
            options,
        }
    };
    let plain = || Value::Null;
    vec![
        s(
            "gopls",
            "go",
            "go.work go.mod",
            json!({"pullDiagnostics":true,"diagnosticsTrigger":"Save","watchedFileDelay":"0s"}),
        ),
        // A separate target directory keeps cargo commands from waiting on the server.
        s(
            "rust-analyzer",
            "rs:rust",
            "Cargo.toml",
            json!({"checkOnSave":false,"cargo":{"targetDir":true}}),
        ),
        // TypeScript 7 has a server built in. Older versions need a wrapper.
        s("tsc --lsp --stdio", SCRIPT, "", plain()),
        s("tsgo --lsp --stdio", SCRIPT, "", plain()),
        s("vtsls --stdio", SCRIPT, "", plain()),
        s(
            "typescript-language-server --stdio",
            SCRIPT,
            "",
            json!({
            "disableAutomaticTypingAcquisition":true,
            "tsserver":{"useSyntaxServer":"never","useClientFileWatcher":true}}),
        ),
        s(
            "basedpyright-langserver --stdio",
            "py:python pyi:python",
            "pyrightconfig.json",
            plain(),
        ),
        s(
            "pyright-langserver --stdio",
            "py:python pyi:python",
            "pyrightconfig.json",
            plain(),
        ),
        s("ty server", "py:python pyi:python", "", plain()),
        s("pylsp", "py:python pyi:python", "", plain()),
        s(
            "clangd --background-index",
            "c cc:cpp cpp cxx:cpp h:cpp hh:cpp hpp:cpp hxx:cpp m:objective-c mm:objective-cpp",
            "",
            plain(),
        ),
        s("jdtls", "java", "", plain()),
        s("kotlin-lsp --stdio", "kt:kotlin kts:kotlin", "", plain()),
        s(
            "kotlin-language-server",
            "kt:kotlin kts:kotlin",
            "",
            plain(),
        ),
        s("csharp-ls", "cs:csharp", "", plain()),
        s("metals", "scala sbt:scala", "", plain()),
        s("sourcekit-lsp", "swift", "Package.swift", plain()),
        s("zls", "zig", "build.zig", plain()),
        s("ruby-lsp", "rb:ruby rake:ruby", "Gemfile", plain()),
        s("solargraph stdio", "rb:ruby rake:ruby", "Gemfile", plain()),
        s("intelephense --stdio", "php", "composer.json", plain()),
        s("phpactor language-server", "php", "composer.json", plain()),
        s("lua-language-server", "lua", "", plain()),
        s("dart language-server", "dart", "pubspec.yaml", plain()),
        s("elixir-ls", "ex:elixir exs:elixir", "mix.exs", plain()),
        s(
            "haskell-language-server-wrapper --lsp",
            "hs:haskell lhs:haskell",
            "",
            plain(),
        ),
        s("ocamllsp", "ml:ocaml mli:ocaml", "dune-project", plain()),
        s("nixd", "nix", "", plain()),
        s(
            "terraform-ls serve",
            "tf:terraform tfvars:terraform-vars",
            "",
            plain(),
        ),
    ]
}

fn config_path() -> Option<PathBuf> {
    if let Some(path) = env::var_os("ST_CONFIG") {
        return Some(path.into());
    }
    let base = env::var_os("XDG_CONFIG_HOME")
        .or_else(|| env::var_os("APPDATA"))
        .map(PathBuf::from)
        .or_else(|| Some(home()?.join(".config")))?;
    Some(base.join("structured-tools/config.json"))
}

fn home() -> Option<PathBuf> {
    env::var_os("HOME")
        .or_else(|| env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
}

// {"servers":{"NAME":{"command":[..],"languages":{"ext":"id"},"roots":[..],
//   "options":{..},"enabled":false}}}
// A new server goes first, so it also replaces a built-in choice.
fn configure(specs: &mut Vec<Spec>, config: &Value) -> Result<()> {
    for (name, row) in config["servers"].as_object().into_iter().flatten() {
        let at = specs.iter().position(|s| s.name == *name);
        if row["enabled"] == false {
            specs.retain(|s| s.name != *name);
            continue;
        }
        let mut spec = at.map(|i| specs[i].clone()).unwrap_or(Spec {
            name: name.clone(),
            command: vec![],
            languages: vec![],
            roots: vec![],
            options: Value::Null,
            opens: true,
        });
        let words = |key: &str| -> Option<Vec<String>> {
            let rows = row[key].as_array()?;
            rows.iter().map(|v| v.as_str().map(str::to_owned)).collect()
        };
        if let Some(command) = words("command") {
            spec.command = command;
        }
        if let Some(roots) = words("roots") {
            spec.roots = roots;
        }
        if let Some(map) = row["languages"].as_object() {
            spec.languages = map
                .iter()
                .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned())))
                .collect();
        }
        if let Some(options) = row.get("options") {
            spec.options = options.clone();
        }
        ensure!(
            !spec.command.is_empty() && !spec.languages.is_empty(),
            "server {name} needs a command and languages"
        );
        match at {
            Some(i) => specs[i] = spec,
            None => specs.insert(0, spec),
        }
    }
    Ok(())
}

pub fn variable(name: &str) -> String {
    let name = name.replace(|c: char| !c.is_ascii_alphanumeric(), "_");
    format!("ST_{}", name.to_ascii_uppercase())
}

pub struct Registry {
    specs: Vec<Spec>,
    dirs: Vec<PathBuf>,
}

impl Registry {
    pub fn load() -> Result<Self> {
        let mut specs = builtin();
        if let Some(path) = config_path().filter(|p| p.is_file()) {
            let mut read = || -> Result<()> {
                configure(&mut specs, &serde_json::from_slice(&fs::read(&path)?)?)
            };
            read().map_err(|e| format!("{}: {e}", path.display()))?;
        }
        let mut dirs: Vec<PathBuf> = env::var_os("PATH")
            .iter()
            .flat_map(env::split_paths)
            .collect();
        // Agents often run with a shorter PATH than a login shell.
        if env::var_os("ST_ONLY_PATH").is_none()
            && let Some(home) = home()
        {
            for dir in [
                "go/bin",
                ".cargo/bin",
                ".local/bin",
                ".npm-global/bin",
                ".bun/bin",
                ".local/share/pnpm",
                ".local/share/mise/shims",
                ".local/share/nvim/mason/bin",
            ] {
                dirs.push(home.join(dir));
            }
        }
        dirs.retain(|d| d.is_absolute());
        Ok(Self { specs, dirs })
    }

    pub fn resolve(&self, file: &Path, root: &Path) -> Result<Resolved> {
        let ext = file
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or_default();
        let mut tried = vec![];
        for spec in &self.specs {
            let Some((_, language)) = spec.languages.iter().find(|(e, _)| e == ext) else {
                continue;
            };
            match self.program(spec, root) {
                Some(program) => {
                    return Ok(Resolved {
                        program,
                        language: language.clone(),
                        root: workspace(spec, file, root),
                        spec: spec.clone(),
                    });
                }
                None => tried.push(spec.name.as_str()),
            }
        }
        ensure!(
            !tried.is_empty(),
            "no language server is known for .{ext} files, add one to the config"
        );
        Err(format!(
            "no language server for .{ext} files. Install one of: {}",
            tried.join(", ")
        )
        .into())
    }

    fn program(&self, spec: &Spec, root: &Path) -> Option<PathBuf> {
        if let Some(path) = env::var_os(variable(&spec.name)) {
            return Some(path.into());
        }
        let raw = Path::new(&spec.command[0]);
        let found = if raw.is_absolute() {
            raw.is_file().then(|| raw.to_owned())
        } else {
            // A repository must not choose the program that inspects it, also
            // when PATH reaches it through a link, such as /tmp on macOS.
            let outside = |dir: &Path| {
                !dir.starts_with(root) && !real(dir).is_ok_and(|d| d.starts_with(root))
            };
            self.dirs.iter().find_map(|dir| {
                executable(dir, &spec.command[0]).filter(|p| p.parent().is_some_and(outside))
            })
        }?;
        let native = spec.command.get(1).is_some_and(|a| a == "--lsp");
        (spec.name != "tsc" || !native || native_typescript(&found)).then_some(found)
    }
}

fn executable(dir: &Path, name: &str) -> Option<PathBuf> {
    let names: &[&str] = if cfg!(windows) {
        &[".exe", ".cmd", ".bat"]
    } else {
        &[""]
    };
    names.iter().find_map(|suffix| {
        let path = dir.join(format!("{name}{suffix}"));
        let meta = path.metadata().ok().filter(fs::Metadata::is_file)?;
        #[cfg(unix)]
        if std::os::unix::fs::PermissionsExt::mode(&meta.permissions()) & 0o111 == 0 {
            return None;
        }
        let _ = meta;
        Some(path)
    })
}

// Read the package next to the executable instead of running it.
fn native_typescript(exe: &Path) -> bool {
    let real = exe.canonicalize().unwrap_or_else(|_| exe.to_owned());
    let version = real.ancestors().skip(1).take(4).find_map(|dir| {
        let nested = dir.join("node_modules/typescript/package.json");
        [dir.join("package.json"), nested]
            .into_iter()
            .find_map(|p| {
                let data: Value = serde_json::from_slice(&fs::read(p).ok()?).ok()?;
                let version = data["version"].as_str()?.to_owned();
                (data["name"] == "typescript").then_some(version)
            })
    });
    version
        .and_then(|v| v.split('.').next()?.parse::<u32>().ok())
        .is_some_and(|major| major >= 7)
}

// Prefer a multi-package workspace over the nearest package, so a query sees
// every package in it.
fn workspace(spec: &Spec, file: &Path, root: &Path) -> PathBuf {
    let dirs = || {
        file.ancestors()
            .skip(1)
            .take_while(|d| relative(root, d).is_some())
    };
    let shared = |d: &&Path| match spec.name.as_str() {
        "gopls" => d.join("go.work").is_file(),
        "rust-analyzer" => fs::read_to_string(d.join("Cargo.toml"))
            .is_ok_and(|t| t.lines().any(|l| l.trim_start().starts_with("[workspace"))),
        _ => false,
    };
    let near = |d: &&Path| spec.roots.iter().any(|r| d.join(r).is_file());
    let hit = dirs().find(shared).or_else(|| dirs().find(near));
    plain(hit.unwrap_or(root)).to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(tag: &str) -> PathBuf {
        let dir = env::temp_dir().join(format!("st-registry-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        real(&dir).unwrap()
    }
    fn put(path: PathBuf, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text).unwrap();
        #[cfg(unix)]
        fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    }

    #[test]
    fn configuration_overrides_and_adds() {
        let mut specs = builtin();
        let config = json!({"servers":{
            "gopls":{"options":{"env":{}}},
            "pylsp":{"enabled":false},
            "mine":{"command":["/x/mine","--stdio"],"languages":{"go":"go"},"roots":["m"]}}});
        configure(&mut specs, &config).unwrap();
        assert_eq!(specs[0].name, "mine");
        assert!(specs[0].opens);
        let gopls = specs.iter().find(|s| s.name == "gopls").unwrap();
        assert_eq!(gopls.options, json!({"env":{}}));
        assert_eq!(gopls.command, ["gopls"]);
        assert!(!specs.iter().any(|s| s.name == "pylsp"));
        let bad = json!({"servers":{"x":{"command":["x"]}}});
        assert!(configure(&mut specs, &bad).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn typescript_seven_and_repository_programs() {
        let dir = temp("find");
        let repo = dir.join("repo");
        put(repo.join("bin/gopls"), "");
        put(dir.join("ts/node_modules/typescript/bin/tsc"), "");
        let package = dir.join("ts/node_modules/typescript/package.json");
        put(
            package.clone(),
            r#"{"name":"typescript","version":"5.9.3"}"#,
        );
        put(dir.join("bin/typescript-language-server"), "");
        let registry = Registry {
            specs: builtin(),
            dirs: vec![
                repo.join("bin"),
                dir.join("ts/node_modules/typescript/bin"),
                dir.join("bin"),
            ],
        };
        let name = |file: &str| {
            registry
                .resolve(&repo.join(file), &repo)
                .map(|r| r.spec.name)
        };
        assert_eq!(name("a.ts").unwrap(), "typescript-language-server");
        put(package, r#"{"name":"typescript","version":"7.1.2"}"#);
        assert_eq!(name("a.ts").unwrap(), "tsc");
        // Only the copy inside the repository exists.
        assert!(
            name("a.go")
                .unwrap_err()
                .to_string()
                .contains("Install one of: gopls")
        );
        assert!(
            name("a.xyz")
                .unwrap_err()
                .to_string()
                .contains("add one to the config")
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn workspaces_cover_every_package() {
        let dir = temp("roots");
        put(dir.join("Cargo.toml"), "[workspace.package]\n");
        put(dir.join("a/Cargo.toml"), "[package]\n");
        put(dir.join("go/x/go.mod"), "module x\n");
        put(dir.join("go/x/y/go.mod"), "module y\n");
        let specs = builtin();
        let root = |name: &str, file: &str| {
            let spec = specs.iter().find(|s| s.name == name).unwrap();
            relative(&dir, &workspace(spec, &dir.join(file), &dir)).unwrap()
        };
        assert_eq!(root("rust-analyzer", "a/src/lib.rs"), "");
        assert_eq!(root("gopls", "go/x/y/z/a.go"), "go/x/y");
        put(dir.join("go/go.work"), "");
        assert_eq!(root("gopls", "go/x/y/z/a.go"), "go");
        assert_eq!(root("tsc", "web/a.ts"), "");
        fs::remove_dir_all(dir).unwrap();
    }
}
