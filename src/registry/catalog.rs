// SPDX-License-Identifier: MPL-2.0
// Initial metadata adapted from Helix (MPL-2.0) and Mason (Apache-2.0).
// https://github.com/helix-editor/helix/blob/ffcec2edeb996a0169ca50e5d3e707cf1a1fb4b4/languages.toml
// https://github.com/mason-org/mason-registry/releases/tag/2026-12-13-sleepy-rule
use super::Role;

type Associations = &'static [(&'static str, &'static str)];

pub(super) struct Builtin {
    pub name: &'static str,
    pub command: &'static [&'static str],
    pub languages: Associations,
    pub filenames: Associations,
    pub markers: &'static [&'static str],
    pub priority: i32,
    pub role: Role,
    pub require_marker: bool,
    pub enabled: bool,
    pub aliases: &'static [&'static str],
    pub fallback: Option<&'static str>,
}

const fn server(
    command: &'static [&'static str],
    languages: Associations,
    markers: &'static [&'static str],
    priority: i32,
) -> Builtin {
    Builtin {
        name: command[0],
        command,
        languages,
        filenames: &[],
        markers,
        priority,
        role: Role::Primary,
        require_marker: false,
        enabled: true,
        aliases: &[],
        fallback: None,
    }
}

const JS_TS: Associations = &[
    ("ts", "typescript"),
    ("cts", "typescript"),
    ("mts", "typescript"),
    ("tsx", "typescriptreact"),
    ("js", "javascript"),
    ("cjs", "javascript"),
    ("mjs", "javascript"),
    ("jsx", "javascriptreact"),
];
const C_FAMILY: Associations = &[
    ("c", "c"),
    ("cc", "cpp"),
    ("cpp", "cpp"),
    ("cxx", "cpp"),
    ("c++", "cpp"),
    ("h", "cpp"),
    ("hh", "cpp"),
    ("hpp", "cpp"),
    ("hxx", "cpp"),
    ("h++", "cpp"),
    ("ipp", "cpp"),
    ("tpp", "cpp"),
    ("ixx", "cpp"),
    ("txx", "cpp"),
    ("cppm", "cpp"),
    ("inl", "cpp"),
    ("m", "objective-c"),
    ("mm", "objective-cpp"),
];
const SYSTEMD: Associations = &[
    ("automount", "systemd"),
    ("build", "systemd"),
    ("container", "systemd"),
    ("device", "systemd"),
    ("image", "systemd"),
    ("kube", "systemd"),
    ("mount", "systemd"),
    ("network", "systemd"),
    ("nspawn", "systemd"),
    ("path", "systemd"),
    ("scope", "systemd"),
    ("service", "systemd"),
    ("slice", "systemd"),
    ("socket", "systemd"),
    ("swap", "systemd"),
    ("target", "systemd"),
    ("timer", "systemd"),
    ("volume", "systemd"),
];
const WEB: Associations = &[
    ("ts", "typescript"),
    ("cts", "typescript"),
    ("mts", "typescript"),
    ("tsx", "typescriptreact"),
    ("js", "javascript"),
    ("cjs", "javascript"),
    ("mjs", "javascript"),
    ("jsx", "javascriptreact"),
    ("html", "html"),
    ("css", "css"),
    ("vue", "vue"),
    ("svelte", "svelte"),
    ("astro", "astro"),
];
const BIOME: Associations = &[
    ("ts", "typescript"),
    ("cts", "typescript"),
    ("mts", "typescript"),
    ("tsx", "typescriptreact"),
    ("js", "javascript"),
    ("cjs", "javascript"),
    ("mjs", "javascript"),
    ("jsx", "javascriptreact"),
    ("json", "json"),
    ("jsonc", "jsonc"),
    ("css", "css"),
];
const PYTHON: Associations = &[("py", "python"), ("pyi", "python")];
const PROSE: Associations = &[
    ("md", "markdown"),
    ("markdown", "markdown"),
    ("txt", "plaintext"),
    ("tex", "latex"),
    ("rst", "restructuredtext"),
];
const ERLANG: Associations = &[("app", "erlang"), ("erl", "erlang"), ("hrl", "erlang")];
const RUBY: Associations = &[
    ("rb", "ruby"),
    ("rake", "ruby"),
    ("gemspec", "ruby"),
    ("ru", "ruby"),
];
const MARKDOWN: Associations = &[
    ("md", "markdown"),
    ("livemd", "markdown"),
    ("markdown", "markdown"),
    ("mdx", "markdown"),
    ("mkd", "markdown"),
    ("mkdn", "markdown"),
    ("mdwn", "markdown"),
    ("mdown", "markdown"),
    ("markdn", "markdown"),
    ("mdtxt", "markdown"),
    ("mdtext", "markdown"),
    ("workbook", "markdown"),
];
const TOML_FILES: Associations = &[
    (".mise.toml", "toml"),
    ("cargo.lock", "toml"),
    ("cliff.toml", "toml"),
    ("containers.conf", "toml"),
    ("cross.toml", "toml"),
    ("mise.toml", "toml"),
    ("mounts.conf", "toml"),
    ("pdm.lock", "toml"),
    ("poetry.lock", "toml"),
    ("policy.conf", "toml"),
    ("registries.conf", "toml"),
    ("staticcheck.conf", "toml"),
    ("storage.conf", "toml"),
    ("uv.lock", "toml"),
];
const JS_ROOTS: &[&str] = &[
    "pnpm-workspace.yaml",
    "tsconfig.json",
    "jsconfig.json",
    "package.json",
];

// Keep entries alphabetical. Only set fields that differ from server() defaults.
#[rustfmt::skip]
pub(super) const SERVERS: &[Builtin] = &[
    Builtin {
        enabled: false,
        ..server(&["actions-languageserver", "--stdio"], &[("yml", "github-actions-workflow"), ("yaml", "github-actions-workflow")], &[], 105)
    },
    Builtin {
        name: "ada-gpr-language-server",
        aliases: &["ada-gpr"],
        ..server(&["ada_language_server", "--language-gpr"], &[("gpr", "gpr")], &["alire.toml"], 50)
    },
    server(&["ada_language_server"], &[("adb", "ada"), ("ads", "ada")], &["alire.toml"], 50),
    Builtin { enabled: false, ..server(&["als"], &[("agda", "agda")], &[], 50) },
    server(&["amber-lsp"], &[("ab", "amber")], &[], 50),
    Builtin { enabled: false, role: Role::Auxiliary, ..server(&["ameba-ls"], &[("cr", "crystal")], &["shard.yml", "shard.lock"], 50) },
    Builtin {
        enabled: false,
        ..server(&["ansible-language-server", "--stdio"], &[("yml", "ansible"), ("yaml", "ansible")], &["ansible.cfg"], 105)
    },
    server(&["asm-lsp"], &[("asm", "nasm"), ("nasm", "nasm"), ("s", "gas")], &[], 50),
    // Requires initialization_options.typescript.tsdk.
    Builtin { enabled: false, ..server(&["astro-ls", "--stdio"], &[("astro", "astro")], &["package.json"], 50) },
    server(&["awk-language-server"], &[("awk", "awk"), ("gawk", "awk"), ("mawk", "awk"), ("nawk", "awk")], &[], 50),
    Builtin {
        aliases: &["basedpyright"],
        ..server(&["basedpyright-langserver", "--stdio"], PYTHON, &["pyproject.toml", "pyrightconfig.json", "setup.py", "requirements.txt"], 100)
    },
    Builtin {
        filenames: &[(".bashrc", "shellscript"), (".bash_profile", "shellscript"), (".bash_login", "shellscript"), (".bash_logout", "shellscript"), (".profile", "shellscript"), (".bash_aliases", "shellscript")],
        ..server(&["bash-language-server", "start"], &[("sh", "shellscript"), ("bash", "shellscript")], &[], 100)
    },
    server(&["bass", "--lsp"], &[("bass", "bass")], &[], 50),
    Builtin { filenames: &[(".bazelrc", "bazelrc")], ..server(&["bazelrc-lsp", "lsp"], &[], &[], 100) },
    server(&["beancount-language-server"], &[("bean", "beancount"), ("beancount", "beancount")], &[], 50),
    Builtin {
        fallback: Some("bicep-lsp"),
        aliases: &["bicep-lsp"],
        ..server(&["bicep-langserver"], &[("bicep", "bicep"), ("bicepparam", "bicep")], &[], 50)
    },
    Builtin {
        aliases: &["biome-lsp-proxy"],
        role: Role::Auxiliary,
        require_marker: true,
        ..server(&["biome", "lsp-proxy"], BIOME, &["biome.json", "biome.jsonc"], 50)
    },
    Builtin {
        fallback: Some("language-server-bitbake"),
        aliases: &["language-server-bitbake"],
        ..server(&["bitbake-language-server"], &[("bb", "bitbake"), ("bbappend", "bitbake"), ("bbclass", "bitbake")], &[], 50)
    },
    server(&["blueprint-compiler", "lsp"], &[("blp", "blueprint")], &[], 50),
    Builtin {
        require_marker: true,
        filenames: &[("build", "starlark"), ("buck", "starlark"), ("workspace", "starlark"), ("workspace.bzlmod", "starlark"), ("package", "starlark")],
        ..server(&["buck2", "lsp"], &[("bzl", "starlark"), ("bazel", "starlark"), ("star", "starlark"), ("bxl", "starlark")], &[".buckconfig"], 100)
    },
    server(&["buf", "lsp", "serve", "--timeout", "0"], &[("proto", "proto")], &["buf.yaml", "buf.work.yaml"], 105),
    Builtin {
        fallback: Some("c3lsp"),
        aliases: &["c3lsp"],
        ..server(&["c3-lsp"], &[("c3", "c3"), ("c3i", "c3"), ("c3t", "c3")], &["project.json"], 50)
    },
    server(&["cairo-language-server"], &[("cairo", "cairo")], &[], 50),
    server(&["circom-lsp"], &[("circom", "circom")], &["package.json"], 50),
    server(&["cl-lsp"], &[("lisp", "common-lisp"), ("asd", "common-lisp"), ("cl", "common-lisp"), ("l", "common-lisp"), ("lsp", "common-lisp"), ("ny", "common-lisp"), ("podsl", "common-lisp"), ("ros", "common-lisp"), ("sexp", "common-lisp")], &[], 50),
    server(&["clangd"], C_FAMILY, &["compile_commands.json", "compile_flags.txt", "CMakeLists.txt", ".clangd"], 100),
    server(&["clarinet", "lsp"], &[("clar", "clarity")], &["Clarinet.toml"], 50),
    server(&["clojure-lsp"], &[("boot", "clojure"), ("clj", "clojure"), ("cljc", "clojure"), ("clje", "clojure"), ("cljr", "clojure"), ("cljs", "clojure"), ("cljx", "clojure"), ("edn", "clojure")], &["build.boot", "deps.edn", "project.clj", "shadow-cljs.edn"], 50),
    Builtin { filenames: &[("cmakelists.txt", "cmake")], ..server(&["cmake-language-server"], &[("cmake", "cmake")], &[], 49) },
    server(&["codeql", "execute", "language-server", "--check-errors=ON_CHANGE"], &[("ql", "codeql"), ("qll", "codeql")], &[], 50),
    Builtin {
        filenames: &[("commit_editmsg", "git-commit"), ("merge_msg", "git-commit"), ("tag_editmsg", "git-commit")],
        ..server(&["commit-lsp", "run"], &[], &[], 50)
    },
    Builtin { require_marker: true, ..server(&["coq-lsp"], &[("v", "coq")], &["_CoqProject", "_RocqProject"], 105) },
    server(&["crystalline", "--stdio"], &[("cr", "crystal")], &["shard.lock", "shard.yml"], 50),
    server(&["csharp-ls"], &[("cs", "csharp")], &["global.json", "Directory.Build.props"], 90),
    server(&["cue", "lsp", "serve"], &[("cue", "cue")], &["cue.mod"], 50),
    server(&["dart", "language-server", "--protocol=lsp"], &[("dart", "dart")], &["pubspec.yaml"], 100),
    server(&["debian-lsp"], &[("dsc", "debian"), ("changes", "debian")], &[], 50),
    Builtin { aliases: &["deno-lsp"], require_marker: true, ..server(&["deno", "lsp"], JS_TS, &["deno.json", "deno.jsonc"], 109) },
    server(&["dhall-lsp-server"], &[("dhall", "dhall")], &[], 50),
    Builtin { require_marker: true, ..server(&["djlsp"], &[("html", "htmldjango")], &["manage.py"], 105) },
    Builtin {
        filenames: &[("compose.yaml", "dockercompose"), ("compose.yml", "dockercompose"), ("docker-compose.yaml", "dockercompose"), ("docker-compose.yml", "dockercompose")],
        ..server(&["docker-compose-langserver", "--stdio"], &[], &["compose.yaml", "compose.yml", "docker-compose.yaml", "docker-compose.yml"], 102)
    },
    Builtin {
        filenames: &[("dockerfile", "dockerfile"), ("containerfile", "dockerfile")],
        ..server(&["docker-langserver", "--stdio"], &[("dockerfile", "dockerfile")], &[], 100)
    },
    Builtin {
        filenames: &[("compose.yaml", "dockercompose"), ("compose.yml", "dockercompose"), ("containerfile", "dockerfile"), ("docker-bake.hcl", "dockerbake"), ("docker-bake.override.hcl", "dockerbake"), ("docker-compose.yaml", "dockercompose"), ("docker-compose.yml", "dockercompose"), ("dockerfile", "dockerfile")],
        ..server(&["docker-language-server", "start", "--stdio"], &[("containerfile", "dockerfile"), ("dockerfile", "dockerfile")], &["Containerfile", "Dockerfile", "compose.yaml", "compose.yml", "docker-compose.yaml", "docker-compose.yml"], 105)
    },
    server(&["dot-language-server", "--stdio"], &[("dot", "dot")], &[], 50),
    server(&["drools-lsp"], &[("drl", "drools")], &["pom.xml"], 50),
    server(&["dts-lsp"], &[("dts", "devicetree"), ("dtsi", "devicetree")], &[], 50),
    Builtin { filenames: &[("earthfile", "earthfile")], ..server(&["earthlyls"], &[], &["Earthfile"], 50) },
    server(&["ebnfer"], &[("ebnf", "ebnf")], &[], 50),
    server(&["eiffel-language-server"], &[("e", "eiffel")], &[], 50),
    server(&["elixir-ls"], &[("ex", "elixir"), ("exs", "elixir"), ("heex", "heex")], &["mix.exs"], 90),
    server(&["elm-language-server"], &[("elm", "elm")], &["elm.json"], 50),
    // The archived erlang_ls project recommends ELP.
    Builtin {
        filenames: &[("rebar.config", "erlang"), ("rebar.lock", "erlang")],
        ..server(&["elp", "server"], ERLANG, &["rebar.config", "rebar.config.script", ".elp.toml", "erlang.mk"], 100)
    },
    server(&["elvish", "-lsp"], &[("elv", "elvish")], &[], 50),
    server(&["ember-language-server", "--stdio"], &[("gjs", "gjs"), ("gts", "gts")], &["ember-cli-build.js", "package.json"], 48),
    Builtin { enabled: false, role: Role::Auxiliary, ..server(&["emmet-language-server", "--stdio"], WEB, &[], 50) },
    server(&["emmylua_ls"], &[("lua", "lua")], &[".emmyrc.json"], 90),
    Builtin {
        aliases: &["erlang-ls"],
        filenames: &[("rebar.config", "erlang"), ("rebar.lock", "erlang")],
        ..server(&["erlang_ls", "--transport", "stdio"], ERLANG, &["rebar.config"], 80)
    },
    Builtin {
        filenames: &[("mix.lock", "elixir")],
        ..server(&["expert", "--stdio"], &[("ex", "elixir"), ("exs", "elixir"), ("heex", "heex")], &["mix.exs", "mix.lock"], 100)
    },
    server(&["fennel-ls"], &[("fnl", "fennel"), ("fnlm", "fennel")], &[], 50),
    server(&["fish-lsp", "start"], &[("fish", "fish")], &[], 50),
    server(&["forc", "lsp"], &[("sw", "sway")], &["Forc.toml", "Forc.lock"], 50),
    server(&["forth-lsp"], &[("forth", "forth"), ("fth", "forth"), ("4th", "forth")], &[], 50),
    server(&["fortls", "--lowercase_intrinsics"], &[("f", "fortran"), ("f03", "fortran"), ("f90", "fortran"), ("f95", "fortran"), ("for", "fortran")], &["fpm.toml"], 50),
    server(&["fsautocomplete"], &[("fs", "fsharp"), ("fsi", "fsharp"), ("fsscript", "fsharp"), ("fsx", "fsharp")], &[], 50),
    server(&["ghostty-ls"], &[("ghostty", "ghostty")], &[], 50),
    Builtin { filenames: &[(".gitlab-ci.yml", "gitlab-ci")], ..server(&["gitlab-ci-ls"], &[], &[], 105) },
    server(&["gleam", "lsp"], &[("gleam", "gleam")], &["gleam.toml"], 100),
    server(&["glsl_analyzer"], &[("comp", "glsl"), ("frag", "glsl"), ("geom", "glsl"), ("glsl", "glsl"), ("tesc", "glsl"), ("tese", "glsl"), ("vert", "glsl")], &[], 50),
    server(&["glsld", "--stdio"], &[("glsl", "glsl"), ("vert", "glsl"), ("tesc", "glsl"), ("tese", "glsl"), ("geom", "glsl"), ("frag", "glsl"), ("comp", "glsl")], &[], 49),
    Builtin {
        enabled: false,
        role: Role::Auxiliary,
        ..server(&["golangci-lint-langserver"], &[("go", "go")], &["go.work", "go.mod"], 50)
    },
    Builtin {
        filenames: &[("go.mod", "go.mod"), ("go.sum", "go.sum"), ("go.work", "go.work")],
        ..server(&["gopls"], &[("go", "go"), ("gotmpl", "gotmpl")], &["go.work", "go.mod"], 100)
    },
    server(&["graphql-lsp", "server", "-m", "stream"], &[("graphql", "graphql"), ("gql", "graphql")], &[], 100),
    server(&["hare-lsp", "-S"], &[("ha", "hare")], &[], 50),
    Builtin { enabled: false, role: Role::Auxiliary, ..server(&["harper-ls", "--stdio"], PROSE, &[], 50) },
    Builtin {
        aliases: &["hls"],
        ..server(&["haskell-language-server-wrapper", "--lsp"], &[("hs", "haskell"), ("lhs", "lhaskell"), ("cabal", "cabal")], &["stack.yaml", "cabal.project"], 100)
    },
    server(&["hdls"], &[("hdl", "hdl")], &[], 50),
    Builtin {
        enabled: false,
        require_marker: true,
        ..server(&["helm_ls", "serve"], &[("yaml", "helm"), ("yml", "helm"), ("tpl", "helm")], &["Chart.yaml"], 105)
    },
    Builtin { require_marker: true, ..server(&["hyprls"], &[("conf", "hyprlang")], &["hyprland.conf"], 50) },
    server(&["hyuga"], &[("hy", "hy")], &["pyproject.toml"], 50),
    server(&["idris2-lsp"], &[("idr", "idris")], &[], 50),
    server(&["intelephense", "--stdio"], &[("php", "php")], &["composer.json"], 100),
    server(&["jdtls"], &[("java", "java")], &["settings.gradle.kts", "settings.gradle", "pom.xml", "build.gradle", "build.gradle.kts"], 100),
    server(&["jedi-language-server"], PYTHON, &["pyproject.toml", "setup.py"], 60),
    server(&["jq-lsp"], &[("jq", "jq")], &[], 50),
    server(&["jsonnet-language-server"], &[("jsonnet", "jsonnet"), ("libsonnet", "jsonnet")], &["jsonnetfile.json"], 50),
    Builtin { require_marker: true, ..server(&["julia-lsp", "."], &[("jl", "julia")], &["Project.toml", "JuliaProject.toml"], 50) },
    Builtin { filenames: &[(".justfile", "just"), ("justfile", "just")], ..server(&["just-lsp"], &[("just", "just")], &[], 50) },
    server(&["kcl-language-server", "server", "--stdio"], &[("kcl", "kcl")], &[], 50),
    server(&["koka", "--language-server", "--lsstdio"], &[("kk", "koka")], &[], 50),
    server(&["kotlin-language-server"], &[("kt", "kotlin"), ("kts", "kotlin")], &["settings.gradle.kts", "settings.gradle", "build.gradle.kts"], 100),
    // Mason installs JetBrains’ underlying executable as intellij-server.
    Builtin {
        fallback: Some("intellij-server"),
        aliases: &["intellij-server"],
        ..server(&["kotlin-lsp", "--stdio"], &[("kt", "kotlin"), ("kts", "kotlin")], &["settings.gradle.kts", "settings.gradle", "pom.xml", "build.gradle", "build.gradle.kts"], 105)
    },
    server(&["koto-ls"], &[("koto", "koto")], &[], 50),
    server(&["lake", "serve"], &[("lean", "lean")], &["lakefile.lean", "lakefile.toml"], 50),
    server(&["lemminx"], &[("xml", "xml"), ("xsd", "xml"), ("xsl", "xml"), ("xslt", "xml"), ("svg", "xml")], &[], 100),
    Builtin { enabled: false, role: Role::Auxiliary, ..server(&["ltex-ls"], PROSE, &[], 40) },
    Builtin { enabled: false, role: Role::Auxiliary, ..server(&["ltex-ls-plus"], PROSE, &[], 50) },
    Builtin { aliases: &["lua"], ..server(&["lua-language-server"], &[("lua", "lua")], &[".luarc.json", ".luarc.jsonc"], 100) },
    server(&["luau-lsp", "lsp"], &[("luau", "luau")], &[".darklua.json", ".luaurc", "aftman.toml", "default.project.json", "foreman.toml", "rokit.toml", "selene.toml", "wally.toml"], 50),
    server(&["markdoc-ls", "--stdio"], &[("mdoc", "markdoc")], &[], 50),
    Builtin { filenames: &[("pullreq_editmsg", "markdown")], ..server(&["markdown-oxide"], MARKDOWN, &[".marksman.toml"], 49) },
    server(&["marksman", "server"], &[("md", "markdown"), ("livemd", "markdown"), ("markdown", "markdown"), ("mkd", "markdown"), ("mkdn", "markdown"), ("mdwn", "markdown"), ("mdown", "markdown"), ("markdn", "markdown"), ("mdtxt", "markdown"), ("mdtext", "markdown"), ("workbook", "markdown")], &[".marksman.toml"], 100),
    Builtin { enabled: false, ..server(&["mdx-language-server", "--stdio"], &[("mdx", "mdx")], &["package.json"], 100) },
    Builtin {
        filenames: &[("meson.build", "meson"), ("meson.options", "meson"), ("meson_options.txt", "meson")],
        ..server(&["mesonlsp", "--lsp"], &[], &[], 50)
    },
    server(&["metals"], &[("scala", "scala"), ("sbt", "scala"), ("sc", "scala")], &["build.sbt", "build.sc", "build.gradle", "build.gradle.kts", "pom.xml", ".scala-build"], 50),
    Builtin {
        fallback: Some("millet"),
        aliases: &["millet"],
        ..server(&["millet-ls"], &[("sml", "sml"), ("sig", "sml"), ("fun", "sml")], &["millet.toml"], 50)
    },
    server(&["mint", "tool", "ls"], &[("mint", "mint")], &[], 50),
    Builtin { require_marker: true, ..server(&["mm-lsp-server"], &[("mm", "metamath")], &["set.mm"], 105) },
    Builtin { enabled: false, ..server(&["mm0-rs", "server"], &[("mm0", "mm0"), ("mm1", "mm1")], &[], 50) },
    server(&["mojo-lsp-server"], &[("mojo", "mojo"), ("🔥", "mojo")], &["pixi.toml", "pixi.lock"], 50),
    server(&["moonbit-lsp"], &[("mbt", "moonbit"), ("mbti", "moonbit")], &["moon.mod.json"], 50),
    Builtin { filenames: &[("cmakelists.txt", "cmake")], ..server(&["neocmakelsp", "stdio"], &[("cmake", "cmake")], &[], 50) },
    server(&["nextls", "--stdio"], &[("ex", "elixir"), ("exs", "elixir")], &["mix.exs"], 80),
    Builtin { filenames: &[("nginx.conf", "nginx")], ..server(&["nginx-language-server"], &[], &["nginx.conf"], 50) },
    // Angular and TypeScript must be resolvable from the project root.
    Builtin {
        aliases: &["angular"],
        enabled: false,
        role: Role::Auxiliary,
        ..server(&["ngserver", "--stdio", "--tsProbeLocations", ".", "--ngProbeLocations", "."], &[("ts", "typescript"), ("html", "html")], &["angular.json"], 50)
    },
    server(&["nil"], &[("nix", "nix")], &["flake.nix"], 100),
    server(&["nimlangserver"], &[("nim", "nim"), ("nimble", "nim"), ("nims", "nim")], &[], 50),
    server(&["nimlsp"], &[("nim", "nim"), ("nimble", "nim"), ("nims", "nim")], &[], 30),
    server(&["nixd"], &[("nix", "nix")], &["flake.nix"], 90),
    server(&["nls"], &[("ncl", "nickel")], &[], 50),
    server(&["nu", "--lsp"], &[("nu", "nu"), ("nuon", "nu")], &[], 50),
    Builtin { enabled: false, role: Role::Auxiliary, ..server(&["nu-lint", "--lsp"], &[("nu", "nu"), ("nuon", "nu")], &[], 50) },
    server(&["ocamllsp"], &[("ml", "ocaml"), ("mli", "ocaml")], &["dune-project"], 100),
    server(&["ols"], &[("odin", "odin")], &["main.odin", "ols.json"], 50),
    Builtin {
        fallback: Some("OmniSharp"),
        ..server(&["omnisharp", "--languageserver"], &[("cs", "csharp")], &["global.json", "Directory.Build.props"], 80)
    },
    server(&["openscad-lsp", "--stdio"], &[("scad", "openscad")], &[], 50),
    Builtin { aliases: &["oxfmt-language-server"], enabled: false, role: Role::Auxiliary, ..server(&["oxfmt", "--lsp"], BIOME, &[], 50) },
    Builtin {
        aliases: &["oxlint-language-server"],
        role: Role::Auxiliary,
        require_marker: true,
        ..server(&["oxlint", "--lsp"], JS_TS, &[".oxlintrc.json", ".oxlintrc.jsonc", "oxlint.config.ts", "oxlint.config.mts"], 45)
    },
    server(&["pasls"], &[("pas", "pascal"), ("inc", "pascal"), ("lpr", "pascal"), ("lfm", "pascal")], &[], 50),
    Builtin { enabled: false, ..server(&["pb", "lsp"], &[("proto", "proto")], &[], 50) },
    Builtin {
        filenames: &[(".latexmkrc", "perl"), ("latexmkrc", "perl")],
        ..server(&["perlnavigator", "--stdio"], &[("nqp", "perl"), ("p6", "perl"), ("pl", "perl"), ("pl6", "perl"), ("pm", "perl"), ("pm6", "perl"), ("psgi", "perl"), ("raku", "perl"), ("rakudoc", "perl"), ("rakumod", "perl"), ("rakutest", "perl"), ("t", "perl")], &[], 50)
    },
    server(&["pest-language-server"], &[("pest", "pest")], &[], 50),
    server(&["phpactor", "language-server"], &[("php", "php")], &["composer.json"], 80),
    Builtin { filenames: &[("pklproject", "pkl")], ..server(&["pkl-lsp"], &[("pcf", "pkl"), ("pkl", "pkl")], &[], 50) },
    server(&["pony-lsp", "--stdio"], &[("pony", "ponylang")], &["corral.json", "lock.json"], 50),
    Builtin {
        aliases: &["postgres"],
        ..server(&["postgres-language-server", "lsp-proxy"], &[("sql", "sql")], &["postgres-language-server.jsonc"], 100)
    },
    server(&["prisma-language-server", "--stdio"], &[("prisma", "prisma")], &["package.json"], 50),
    server(&["prolog-lsp"], &[("prolog", "prolog")], &[], 50),
    server(&["protols"], &[("proto", "proto")], &[], 100),
    server(&["puppet-languageserver", "--stdio"], &[("pp", "puppet")], &[], 50),
    server(&["purescript-language-server", "--stdio"], &[("purs", "purescript")], &["bower.json", "spago.dhall", "spago.yaml"], 50),
    server(&["pylsp"], PYTHON, &["pyproject.toml", "setup.py"], 70),
    server(&["pylyzer", "--server"], PYTHON, &["poetry.lock", "pyproject.toml", "pyrightconfig.json", "setup.py"], 30),
    server(&["pyrefly", "lsp"], PYTHON, &["pyrefly.toml", "pyproject.toml"], 80),
    Builtin {
        aliases: &["pyright"],
        ..server(&["pyright-langserver", "--stdio"], PYTHON, &["pyrightconfig.json", "pyproject.toml", "setup.py", "requirements.txt"], 90)
    },
    Builtin {
        enabled: false,
        role: Role::Auxiliary,
        ..server(&["pytest-language-server"], PYTHON, &["pytest.ini", "pyproject.toml"], 50)
    },
    server(&["qmlls"], &[("qml", "qml")], &[], 50),
    Builtin { enabled: false, role: Role::Auxiliary, ..server(&["quick-lint-js", "--lsp-server"], JS_TS, &[], 50) },
    server(&["quint-language-server", "--stdio"], &[("qnt", "quint")], &[], 50),
    Builtin {
        filenames: &[(".rprofile", "r"), ("rprofile.site", "r")],
        ..server(&["r-languageserver"], &[("r", "r"), ("rmd", "rmd")], &[], 50)
    },
    Builtin {
        enabled: false,
        ..server(&["racket", "-l", "racket-langserver"], &[("rkt", "racket"), ("rktd", "racket"), ("rktl", "racket"), ("scrbl", "racket"), ("zuo", "racket")], &[], 50)
    },
    server(&["regal", "language-server"], &[("rego", "rego")], &[".regal", ".regal.yaml"], 100),
    server(&["regols"], &[("rego", "rego")], &[], 80),
    server(&["rescript-language-server", "--stdio"], &[("res", "rescript")], &["bsconfig.json"], 50),
    server(&["ripple-language-server", "--stdio"], &[("ripple", "ripple")], &["package.json"], 50),
    server(&["robotcode", "language-server", "--stdio"], &[("resource", "robotframework"), ("robot", "robotframework")], &[], 50),
    server(&["robotframework_ls"], &[("resource", "robotframework"), ("robot", "robotframework")], &[], 49),
    server(&["ron-lsp"], &[("ron", "ron")], &["Cargo.toml"], 50),
    // Automatic project loading requires trusted projects.
    Builtin {
        enabled: false,
        ..server(&["roslyn-language-server", "--stdio", "--autoLoadProjects"], &[("cake", "csharp"), ("cs", "csharp"), ("csx", "csharp")], &["global.json", "Directory.Build.props"], 100)
    },
    Builtin { enabled: false, ..server(&["rshtml-analyzer", "--stdio"], &[("html", "rshtml")], &["Cargo.lock", "Cargo.toml"], 105) },
    Builtin {
        role: Role::Auxiliary,
        require_marker: true,
        ..server(&["rubocop", "--lsp"], &[("rb", "ruby"), ("rake", "ruby"), ("gemspec", "ruby")], &[".rubocop.yml"], 50)
    },
    Builtin {
        filenames: &[("rakefile", "ruby"), ("gemfile", "ruby"), ("podfile", "ruby"), ("brewfile", "ruby")],
        ..server(&["ruby-lsp"], RUBY, &["Gemfile"], 100)
    },
    Builtin { role: Role::Auxiliary, ..server(&["ruff", "server"], PYTHON, &["ruff.toml", ".ruff.toml", "pyproject.toml"], 50) },
    Builtin {
        enabled: false,
        role: Role::Auxiliary,
        filenames: &[("pullreq_editmsg", "markdown")],
        ..server(&["rumdl", "server"], MARKDOWN, &[".marksman.toml"], 50)
    },
    server(&["rust-analyzer"], &[("rs", "rust")], &["Cargo.toml", "rust-project.json"], 100),
    server(&["serve-d"], &[("d", "d"), ("dd", "d")], &[], 50),
    server(&["slangd"], &[("slang", "slang")], &[], 50),
    server(&["slint-lsp"], &[("slint", "slint")], &[], 50),
    server(&["smalisp"], &[("smali", "smali")], &[], 50),
    server(&["smithy-language-server", "0"], &[("smithy", "smithy")], &["smithy-build.json"], 50),
    Builtin {
        filenames: &[("rakefile", "ruby"), ("gemfile", "ruby"), ("podfile", "ruby"), ("brewfile", "ruby")],
        ..server(&["solargraph", "stdio"], RUBY, &["Gemfile"], 80)
    },
    server(&["solc", "--lsp"], &[("sol", "solidity")], &[], 50),
    server(&["sourcekit-lsp"], &[("swift", "swift"), ("swiftinterface", "swift")], &["Package.swift", "buildServer.json"], 100),
    server(&["sourcepawn-studio"], &[("sp", "sourcepawn")], &[], 50),
    server(&["sql-language-server", "up", "--method", "stdio"], &[("sql", "sql")], &[], 80),
    server(&["sqls"], &[("sql", "sql")], &[], 90),
    Builtin { role: Role::Auxiliary, require_marker: true, ..server(&["sqruff", "lsp"], &[("sql", "sql")], &[".sqruff"], 50) },
    Builtin {
        filenames: &[("buck", "starlark"), ("build", "starlark"), ("package", "starlark"), ("workspace", "starlark"), ("workspace.bzlmod", "starlark")],
        ..server(&["starpls"], &[("bazel", "starlark"), ("bxl", "starlark"), ("bzl", "starlark"), ("star", "starlark")], &[], 50)
    },
    server(&["styx", "lsp"], &[("styx", "styx")], &[], 50),
    server(&["superhtml", "lsp"], &[("asp", "html"), ("aspx", "html"), ("cshtml", "html"), ("htm", "html"), ("html", "html"), ("jshtm", "html"), ("jsp", "html"), ("rhtml", "html"), ("shtml", "html"), ("volt", "html"), ("xht", "html"), ("xhtml", "html")], &[], 49),
    server(&["svelteserver", "--stdio"], &[("svelte", "svelte")], &["svelte.config.js", "svelte.config.ts", "package.json"], 100),
    server(&["svlangserver"], &[("sv", "systemverilog"), ("svh", "systemverilog")], &[], 50),
    server(&["swim", "lsp"], &[("spade", "spade")], &["swim.toml"], 50),
    server(&["systemd-lsp"], SYSTEMD, &[], 50),
    Builtin {
        aliases: &["tailwindcss"],
        enabled: false,
        role: Role::Auxiliary,
        ..server(&["tailwindcss-language-server", "--stdio"], WEB, &["package.json"], 50)
    },
    Builtin { filenames: TOML_FILES, ..server(&["taplo", "lsp", "stdio"], &[("toml", "toml")], &[], 100) },
    server(&["tclsp"], &[("tcl", "tcl"), ("tk", "tcl")], &[], 50),
    server(&["teal-language-server"], &[("tl", "teal")], &["tlconfig.lua"], 50),
    server(&["templ", "lsp"], &[("templ", "templ")], &["go.mod", "go.work"], 50),
    Builtin { filenames: &[("pkgbuild", "pkgbuild")], ..server(&["termux-language-server"], &[], &[], 50) },
    server(&["terraform-ls", "serve"], &[("tf", "terraform"), ("tfvars", "terraform-vars")], &[".terraform.lock.hcl"], 100),
    Builtin { filenames: &[("terragrunt.hcl", "hcl"), ("terragrunt.stack.hcl", "hcl")], ..server(&["terragrunt-ls"], &[], &[], 105) },
    server(&["texlab"], &[("bbx", "latex"), ("bib", "bibtex"), ("cbx", "latex"), ("cls", "latex"), ("dtx", "latex"), ("ins", "latex"), ("rd", "latex"), ("sty", "latex"), ("tex", "latex")], &[], 50),
    Builtin {
        role: Role::Auxiliary,
        require_marker: true,
        ..server(&["tflint", "--langserver"], &[("tf", "terraform")], &[".tflint.hcl"], 50)
    },
    Builtin { filenames: &[("tiltfile", "tilt")], ..server(&["tilt", "lsp", "start"], &[("tiltfile", "tilt")], &[], 50) },
    server(&["tinymist"], &[("typ", "typst"), ("typst", "typst")], &[], 50),
    server(&["tofu-ls", "serve"], &[("tofu", "opentofu"), ("tf", "opentofu"), ("tfvars", "opentofu-vars")], &[".terraform.lock.hcl"], 90),
    Builtin { filenames: TOML_FILES, ..server(&["tombi", "lsp"], &[("toml", "toml")], &[], 49) },
    Builtin {
        filenames: &[("highlights.scm", "tsq"), ("indents.scm", "tsq"), ("injections.scm", "tsq"), ("locals.scm", "tsq"), ("tags.scm", "tsq"), ("textobjects.scm", "tsq")],
        ..server(&["ts_query_ls"], &[], &[], 50)
    },
    // TypeScript before 7 has the same executable name but no LSP mode.
    Builtin { enabled: false, ..server(&["tsc", "--lsp", "--stdio"], JS_TS, JS_ROOTS, 105) },
    // Native preview. Stable TypeScript 7 ships as tsc.
    server(&["tsgo", "--lsp", "--stdio"], JS_TS, JS_ROOTS, 95),
    server(&["tsp-server", "--stdio"], &[("tsp", "typespec")], &["tspconfig.yaml"], 50),
    server(&["ty", "server"], PYTHON, &["ty.toml", "pyproject.toml"], 85),
    Builtin { aliases: &["tsserver"], ..server(&["typescript-language-server", "--stdio"], JS_TS, JS_ROOTS, 90) },
    server(&["v-analyzer"], &[("v", "v"), ("vsh", "v"), ("vv", "v")], &["v.mod"], 52),
    server(&["vala-language-server"], &[("vala", "vala"), ("vapi", "vala")], &[], 50),
    Builtin { enabled: false, role: Role::Auxiliary, ..server(&["vale-ls"], PROSE, &[], 50) },
    server(&["varlink-language-server"], &[("varlink", "varlink")], &[], 50),
    server(&["verible-verilog-ls"], &[("sv", "systemverilog"), ("svh", "systemverilog"), ("v", "verilog"), ("vh", "verilog")], &[], 51),
    server(&["vhdl_ls"], &[("vhd", "vhdl"), ("vhdl", "vhdl")], &[], 50),
    Builtin {
        filenames: &[(".vimrc", "vim"), (".gvimrc", "vim"), ("vimrc", "vim"), ("gvimrc", "vim")],
        ..server(&["vim-language-server", "--stdio"], &[("vim", "vim")], &[], 50)
    },
    Builtin {
        aliases: &["css"],
        ..server(&["vscode-css-language-server", "--stdio"], &[("css", "css"), ("scss", "scss"), ("less", "less")], &[], 100)
    },
    Builtin {
        aliases: &["eslint"],
        role: Role::Auxiliary,
        require_marker: true,
        ..server(&["vscode-eslint-language-server", "--stdio"], JS_TS, &["eslint.config.js", "eslint.config.mjs", "eslint.config.cjs", "eslint.config.ts", "eslint.config.mts", "eslint.config.cts", ".eslintrc", ".eslintrc.js", ".eslintrc.cjs", ".eslintrc.json", ".eslintrc.yml", ".eslintrc.yaml"], 40)
    },
    Builtin { aliases: &["html"], ..server(&["vscode-html-language-server", "--stdio"], &[("html", "html"), ("htm", "html")], &[], 100) },
    Builtin {
        aliases: &["json"],
        filenames: &[("tsconfig.json", "jsonc"), ("jsconfig.json", "jsonc"), (".devcontainer.json", "jsonc"), ("devcontainer.json", "jsonc")],
        ..server(&["vscode-json-language-server", "--stdio"], &[("json", "json"), ("jsonc", "jsonc")], &[], 100)
    },
    server(&["vtsls", "--stdio"], JS_TS, JS_ROOTS, 100),
    server(&["vue-language-server", "--stdio"], &[("vue", "vue")], &["tsconfig.json", "package.json"], 100),
    server(&["wat_server"], &[("wat", "wat")], &[], 50),
    server(&["wgsl-analyzer"], &[("wgsl", "wgsl")], &[], 50),
    server(&["wikitext-lsp", "--stdio"], &[("wikimedia", "wikitext"), ("mediawiki", "wikitext"), ("wikitext", "wikitext")], &[], 50),
    Builtin { aliases: &["yaml"], ..server(&["yaml-language-server", "--stdio"], &[("yaml", "yaml"), ("yml", "yaml")], &[], 100) },
    Builtin { enabled: false, ..server(&["yamma-server"], &[("mm", "metamath")], &[], 50) },
    server(&["yls", "-vv"], &[("yar", "yara"), ("yara", "yara")], &[], 50),
    Builtin {
        enabled: false,
        role: Role::Auxiliary,
        ..server(&["zizmor", "--lsp"], &[("yml", "github-actions-workflow"), ("yaml", "github-actions-workflow")], &[], 105)
    },
    server(&["zls"], &[("zig", "zig"), ("zon", "zig")], &["build.zig", "build.zig.zon"], 100),
    server(&["zuban", "server"], PYTHON, &["poetry.lock", "pyproject.toml", "pyrightconfig.json", "setup.py"], 46),
];
