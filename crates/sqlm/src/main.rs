use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use sqlm::term::Style;
use sqlm::{
    CodegenOptions, Compiler, Diagnostic, FetchPolicy, ProjectConfig, PullOptions, ResolvedProject,
    Severity, TargetLang, TypeChecker, add_git_dependency_with_cache,
    add_path_dependency_with_cache, add_registry_dependency_with_cache, default_registry_url,
    detect_defaults, detect_unsafe_imports_in_package, find_config, generate,
    is_registry_package_name, load_config, load_schema, packages_cache_dir, pull_schema,
    remove_dependency_with_cache, render_example_sqlm, render_sqlm_toml,
    render_starter_schema_sql, resolve_database_url,
    resolve_latest_semver_tag, resolve_latest_tag_for_dependency, resolve_project_with_options,
    sync_project, update_dependency_with_cache,
};

fn has_help_flag(args: &[String]) -> bool {
    args.iter().any(|a| a == "-h" || a == "--help")
}

fn eprint_err(msg: &str) {
    let s = Style::stderr();
    eprintln!("{} {msg}", s.bold_red("error:"));
}

fn format_main_help(s: Style) -> String {
    let ver = env!("CARGO_PKG_VERSION");
    let commands = [
        ("init", "Initialize a new sqlm.toml project in the current directory"),
        ("add", "Add a git or path dependency to sqlm.toml and lock it"),
        ("remove", "Remove a dependency from sqlm.toml and prune sqlm.lock"),
        ("update", "Update a git dependency to a new tag and relock"),
        ("sync", "Fetch and verify git dependencies against sqlm.lock"),
        ("tree", "Display the dependency graph, versions, and required tables"),
        ("schema", "Manage database schema snapshots (pull from Postgres)"),
        ("check", "Type-check and validate .sqlm modules against your schema"),
        ("build", "Compile .sqlm queries and mutations into plain Postgres SQL"),
        ("gen", "Generate typed Python (asyncpg) or TypeScript (pg) bindings"),
        ("lsp", "Start the Language Server Protocol server over stdio"),
    ];

    let mut out = String::new();
    out.push_str(&format!(
        "{} {} {}\n\n",
        s.bold_cyan("sqlm"),
        s.dim(ver),
        s.dim("— Modular Postgres SQL compiler, type-checker, and code generator")
    ));
    out.push_str(&format!(
        "{} {} {} {}\n\n",
        s.bold_yellow("Usage:"),
        s.bold("sqlm"),
        s.cyan("<command>"),
        s.dim("[options]")
    ));
    out.push_str(&format!("{}\n", s.bold_yellow("Commands:")));
    for (name, desc) in commands {
        out.push_str(&format!("  {}  {}\n", s.bold_cyan(&format!("{name:<8}")), desc));
    }
    out.push_str(&format!("\n{}\n", s.bold_yellow("Options:")));
    out.push_str(&format!(
        "  {}  Print help\n",
        s.green(&format!("{:<16}", "-h, --help"))
    ));
    out.push_str(&format!(
        "  {}  Print version\n",
        s.green(&format!("{:<16}", "-V, --version"))
    ));
    out.push_str(&format!(
        "\n{}\n",
        s.dim("Run `sqlm <command> --help` for detailed flags and examples.")
    ));
    out
}

fn format_cmd_help(cmd: &str, sub: Option<&str>, s: Style) -> Option<String> {
    let (title, summary, usage_line, options, examples): (
        &str,
        &str,
        &str,
        &[(&str, &str)],
        &[&str],
    ) = match (cmd, sub) {
        ("init", _) => (
            "sqlm init",
            "Create a sqlm.toml in the current directory (interactive by default).",
            "sqlm init [options]",
            &[
                ("-y, --yes", "Accept detected defaults without prompting"),
                ("-f, --force", "Overwrite an existing sqlm.toml"),
                ("--pull", "Immediately run `sqlm schema pull` after creating sqlm.toml"),
                ("-s, --schema <path>", "Path to schema.sql (default: .sqlm/schema.sql)"),
                ("--database-url-env <VAR>", "Env var holding Postgres URL (default: DATABASE_URL)"),
                ("-u, --database-url <url>", "Explicit Postgres URL when used with --pull"),
                ("--sources <dir>", "Directory containing .sqlm files (default: .)"),
                ("-l, --lang <lang>", "Codegen target: python, typescript, or none"),
                ("-d, --driver <driver>", "Codegen driver: asyncpg or pg"),
                ("-o, --out <file>", "Output path for generated bindings"),
                ("-h, --help", "Print help"),
            ],
            &[
                "sqlm init",
                "sqlm init --yes --pull",
                "sqlm init --yes --lang python --out src/db/queries.py",
            ],
        ),
        ("schema", None) => (
            "sqlm schema",
            "Inspect and snapshot your Postgres database schema.",
            "sqlm schema <subcommand> [options]",
            &[
                ("pull", "Introspect Postgres via pg_catalog and write .sqlm/schema.sql"),
                ("-h, --help", "Print help"),
            ],
            &[
                "sqlm schema pull",
                "sqlm schema pull --help",
            ],
        ),
        ("schema", Some("pull")) => (
            "sqlm schema pull",
            "Introspect a running Postgres database and write DDL to .sqlm/schema.sql.",
            "sqlm schema pull [options]",
            &[
                ("-c, --config <sqlm.toml>", "Path to sqlm.toml (auto-discovered by default)"),
                ("-u, --database-url <url>", "Postgres connection URL (overrides env and .env)"),
                ("-e, --env <VAR>", "Env var to read Postgres URL from (default: DATABASE_URL)"),
                ("--pg-schema <name>", "Postgres schema to introspect (repeatable; default: public)"),
                ("-o, --out <path>", "Output schema file (default: sqlm.toml `schema` or .sqlm/schema.sql)"),
                ("-h, --help", "Print help"),
            ],
            &[
                "sqlm schema pull",
                "sqlm schema pull --env APP_DATABASE_URL",
                "sqlm schema pull --pg-schema public --pg-schema analytics",
            ],
        ),
        ("check", _) => (
            "sqlm check",
            "Parse, resolve imports, and type/nullability-check .sqlm files against your schema.",
            "sqlm check [options] [<file.sqlm>...]",
            &[
                ("-c, --config <sqlm.toml>", "Path to sqlm.toml (auto-discovered by default)"),
                ("-s, --schema <path>", "Path to schema.sql (overrides sqlm.toml)"),
                ("-h, --help", "Print help"),
            ],
            &[
                "sqlm check",
                "sqlm check sql/reports.sqlm",
                "sqlm check --schema .sqlm/schema.sql sql/",
            ],
        ),
        ("build", _) => (
            "sqlm build",
            "Compile .sqlm entry points (query / mut) into standalone Postgres SQL.",
            "sqlm build [options] [<file.sqlm>...]",
            &[
                ("-c, --config <sqlm.toml>", "Path to sqlm.toml (auto-discovered by default)"),
                ("-s, --schema <path>", "Path to schema.sql (overrides sqlm.toml)"),
                ("-o, --out-dir <dir>", "Write one <name>.sql file per entry point (default: stdout)"),
                ("-h, --help", "Print help"),
            ],
            &[
                "sqlm build",
                "sqlm build --out-dir dist/",
                "sqlm build sql/reports.sqlm",
            ],
        ),
        ("gen", _) => (
            "sqlm gen",
            "Generate typed Python (asyncpg) or TypeScript (pg) database modules.",
            "sqlm gen [options] [<file.sqlm>...]",
            &[
                ("-c, --config <sqlm.toml>", "Path to sqlm.toml (auto-discovered by default)"),
                ("-s, --schema <path>", "Path to schema.sql (overrides sqlm.toml)"),
                ("-l, --lang <lang>", "Target language: python or typescript (default: all [[gen]] in sqlm.toml)"),
                ("-d, --driver <driver>", "Driver: asyncpg (python) or pg (typescript)"),
                ("-o, --out <file>", "Write generated module to a file (default: stdout)"),
                ("--type-override <pg=t>", "Override a Postgres type mapping (repeatable, e.g. numeric=number)"),
                ("-h, --help", "Print help"),
            ],
            &[
                "sqlm gen",
                "sqlm gen --lang python --out src/db/queries.py",
                "sqlm gen --lang typescript --type-override numeric=number --out src/db/queries.ts",
            ],
        ),
        ("lsp", _) => (
            "sqlm lsp",
            "Start the sqlm Language Server Protocol server over stdio (used by editor extensions).",
            "sqlm lsp",
            &[("-h, --help", "Print help")],
            &["sqlm lsp"],
        ),
        ("add", _) => (
            "sqlm add",
            "Add a registry, git, or local path dependency to sqlm.toml and lock it.",
            "sqlm add <name|git-url> [--tag <tag>] | sqlm add --path <dir>",
            &[
                ("--tag <tag>", "Git tag to pin (defaults to latest semver v* tag)"),
                ("--path <dir>", "Add a local path dependency instead of a git repository"),
                ("--registry <url>", "Registry repository URL or directory (default: SQLM_REGISTRY_URL or mostlind/sqlm-packages)"),
                ("-c, --config <sqlm.toml>", "Path to sqlm.toml (auto-discovered by default)"),
                ("-h, --help", "Print help"),
            ],
            &[
                "sqlm add sqlm-test-lib",
                "sqlm add sqlm-test-lib --tag v0.1.0",
                "sqlm add https://github.com/mostlind/sqlm-test-lib --tag v0.1.0",
                "sqlm add --path ../sqlm-stripe",
            ],
        ),
        ("remove", _) => (
            "sqlm remove",
            "Remove a dependency from sqlm.toml and prune unused entries from sqlm.lock.",
            "sqlm remove <name> [options]",
            &[
                ("-c, --config <sqlm.toml>", "Path to sqlm.toml (auto-discovered by default)"),
                ("-h, --help", "Print help"),
            ],
            &["sqlm remove sqlm-utils"],
        ),
        ("update", _) => (
            "sqlm update",
            "Update a git dependency to a newer (or specific) tag and relock sqlm.lock.",
            "sqlm update <name> [--tag <tag>] [options]",
            &[
                ("--tag <tag>", "Specific git tag to pin (defaults to latest semver v* tag)"),
                ("-c, --config <sqlm.toml>", "Path to sqlm.toml (auto-discovered by default)"),
                ("-h, --help", "Print help"),
            ],
            &["sqlm update sqlm-test-lib", "sqlm update sqlm-test-lib --tag v0.2.0"],
        ),
        ("tree", _) => (
            "sqlm tree",
            "Print the dependency graph with versions, target dialect, and required tables.",
            "sqlm tree [options]",
            &[
                ("-c, --config <sqlm.toml>", "Path to sqlm.toml (auto-discovered by default)"),
                ("-s, --schema <path>", "Path to schema.sql (overrides sqlm.toml)"),
                ("-h, --help", "Print help"),
            ],
            &["sqlm tree"],
        ),
        ("sync", _) => (
            "sqlm sync",
            "Fetch missing git dependencies into the local cache, verify content hashes, and update sqlm.lock.",
            "sqlm sync [options]",
            &[
                ("-c, --config <sqlm.toml>", "Path to sqlm.toml (auto-discovered by default)"),
                ("-h, --help", "Print help"),
            ],
            &["sqlm sync", "sqlm sync --config path/to/sqlm.toml"],
        ),
        _ => return None,
    };

    let mut out = String::new();
    out.push_str(&format!("{}\n{}\n\n", s.bold_cyan(title), summary));
    out.push_str(&format!(
        "{} {}\n\n",
        s.bold_yellow("Usage:"),
        s.bold(usage_line)
    ));
    let header = if cmd == "schema" && sub.is_none() {
        "Subcommands & Options:"
    } else {
        "Options:"
    };
    out.push_str(&format!("{}\n", s.bold_yellow(header)));
    let pad = options.iter().map(|(f, _)| f.len()).max().unwrap_or(16).max(16);
    for (flag, desc) in options {
        let padded = format!("{flag:<pad$}");
        let styled = if flag.starts_with('-') {
            s.green(&padded)
        } else {
            s.bold_cyan(&padded)
        };
        out.push_str(&format!("  {styled}  {desc}\n"));
    }
    if !examples.is_empty() {
        out.push_str(&format!("\n{}\n", s.bold_yellow("Examples:")));
        for ex in examples {
            out.push_str(&format!("  {}\n", s.dim(ex)));
        }
    }
    Some(out)
}

fn print_main_help(to_stderr: bool) {
    if to_stderr {
        eprint!("{}", format_main_help(Style::stderr()));
    } else {
        print!("{}", format_main_help(Style::stdout()));
    }
}

fn print_cmd_help(cmd: &str, sub: Option<&str>, to_stderr: bool) -> bool {
    let style = if to_stderr {
        Style::stderr()
    } else {
        Style::stdout()
    };
    if let Some(text) = format_cmd_help(cmd, sub, style) {
        if to_stderr {
            eprint!("{text}");
        } else {
            print!("{text}");
        }
        true
    } else {
        false
    }
}

fn default_schema_path() -> PathBuf {
    let dot_sqlm = PathBuf::from(".sqlm/schema.sql");
    if dot_sqlm.is_file() {
        dot_sqlm
    } else {
        PathBuf::from("schema.sql")
    }
}

fn load_optional_config(explicit: Option<&PathBuf>) -> Result<Option<ProjectConfig>, String> {
    if let Some(p) = explicit {
        return load_config(p).map(Some);
    }
    let cwd = std::env::current_dir().map_err(|e| format!("Failed to get cwd: {e}"))?;
    match find_config(&cwd) {
        Some(p) => load_config(&p).map(Some),
        None => Ok(None),
    }
}

fn is_ignored_source_dir(name: &str) -> bool {
    matches!(
        name,
        ".git"
            | ".sqlm"
            | "target"
            | "node_modules"
            | ".venv"
            | "venv"
            | ".uv-cache"
            | "__pycache__"
    )
}

fn collect_sqlm_files_in_dir(dir: &Path, out: &mut Vec<PathBuf>) {
    if let Ok(entries) = std::fs::read_dir(dir) {
        let mut children: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        children.sort();
        for p in children {
            if p.is_dir() {
                let name = p.file_name().and_then(|s| s.to_str()).unwrap_or("");
                if is_ignored_source_dir(name) {
                    continue;
                }
                collect_sqlm_files_in_dir(&p, out);
            } else if p.extension().is_some_and(|e| e == "sqlm") {
                out.push(p);
            }
        }
    }
}

fn collect_sqlm_files(inputs: &[PathBuf]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for p in inputs {
        if p.is_dir() {
            collect_sqlm_files_in_dir(p, &mut out);
        } else if p.extension().is_some_and(|e| e == "sqlm") {
            out.push(p.clone());
        }
    }
    out
}

/// Like `collect_sqlm_files`, but rejects inputs that would otherwise be
/// silently dropped: a path that does not exist, a file that is not a
/// `.sqlm` file, or a set of inputs containing no `.sqlm` files at all.
/// Without this, a renamed `sources` directory or a typo'd path makes
/// `check` / `build` / `gen` succeed on zero files.
fn collect_sqlm_files_checked(inputs: &[PathBuf]) -> Result<Vec<PathBuf>, String> {
    for p in inputs {
        if !p.exists() {
            return Err(format!("Input path '{}' does not exist", p.display()));
        }
        if p.is_file() && !p.extension().is_some_and(|e| e == "sqlm") {
            return Err(format!("Input file '{}' is not a .sqlm file", p.display()));
        }
    }
    let files = collect_sqlm_files(inputs);
    if files.is_empty() {
        let listed = inputs
            .iter()
            .map(|p| p.display().to_string())
            .collect::<Vec<_>>()
            .join(", ");
        return Err(format!("No .sqlm files found in: {listed}"));
    }
    Ok(files)
}

fn print_diagnostics(diags: &[Diagnostic]) {
    let s = Style::stderr();
    for d in diags {
        let label = match d.severity {
            Severity::Error => s.bold_red("error:"),
            Severity::Warning => s.yellow("warning:"),
        };
        if let Some(path) = &d.path {
            if let Ok(src) = std::fs::read_to_string(path) {
                eprintln!("{label} {}", d.format_with_source(&src));
                continue;
            }
        }
        eprintln!("{label} {d}");
    }
}

fn resolve_or_report(
    files: &[PathBuf],
    schema: sqlm::Schema,
    cfg: Option<&ProjectConfig>,
) -> Option<ResolvedProject> {
    let (project, diags) = resolve_project_with_options(
        files,
        schema,
        cfg,
        &HashMap::new(),
        FetchPolicy::AutoFetch,
    );
    if !diags.is_empty() {
        print_diagnostics(&diags);
    }
    if diags.iter().any(|d| d.severity == Severity::Error) {
        None
    } else {
        Some(project)
    }
}

fn run_sync(args: &[String]) -> ExitCode {
    if has_help_flag(args) {
        print_cmd_help("sync", None, false);
        return ExitCode::SUCCESS;
    }

    let mut config_flag: Option<PathBuf> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--config" | "-c" => {
                i += 1;
                if i >= args.len() {
                    eprint_err("Missing value for --config");
                    return ExitCode::FAILURE;
                }
                config_flag = Some(PathBuf::from(&args[i]));
            }
            other => {
                eprint_err(&format!("Unknown argument '{other}'"));
                eprintln!("Run `sqlm sync --help` for usage.");
                return ExitCode::FAILURE;
            }
        }
        i += 1;
    }

    let cfg = match load_optional_config(config_flag.as_ref()) {
        Ok(Some(c)) => c,
        Ok(None) => {
            eprint_err("No sqlm.toml found in current or parent directories");
            return ExitCode::FAILURE;
        }
        Err(msg) => {
            eprint_err(&msg);
            return ExitCode::FAILURE;
        }
    };

    let (res, diags) = sync_project(&cfg, FetchPolicy::AutoFetch);
    if !diags.is_empty() {
        print_diagnostics(&diags);
    }
    if diags.iter().any(|d| d.severity == Severity::Error) {
        return ExitCode::FAILURE;
    }

    let git_count = res.packages.iter().filter(|p| p.commit.is_some()).count();
    let s = Style::stdout();
    for pkg_dir in &res.git_package_roots {
        let unsafe_hits = detect_unsafe_imports_in_package(pkg_dir);
        if !unsafe_hits.is_empty() {
            let files: Vec<String> = unsafe_hits
                .iter()
                .filter_map(|p| p.strip_prefix(pkg_dir).ok())
                .map(|p| p.display().to_string())
                .collect();
            eprintln!(
                "{} package at {} imports 'pg/unsafe' in: {}",
                Style::stderr().yellow("warning:"),
                pkg_dir.display(),
                files.join(", ")
            );
        }
    }
    if res.lockfile_written {
        println!(
            "{} Synced {} git package(s) and updated {}",
            s.bold_green("✓"),
            git_count,
            s.cyan("sqlm.lock")
        );
    } else {
        println!(
            "{} Synced {} git package(s) {}",
            s.bold_green("✓"),
            git_count,
            s.dim("(sqlm.lock up to date)")
        );
    }
    ExitCode::SUCCESS
}

fn find_manifest_path(config_flag: Option<&PathBuf>) -> Result<PathBuf, String> {
    if let Some(p) = config_flag {
        if !p.is_file() {
            return Err(format!("Config file '{}' not found", p.display()));
        }
        return Ok(p.clone());
    }
    let cwd = std::env::current_dir().map_err(|e| format!("Failed to read cwd: {e}"))?;
    find_config(&cwd).ok_or_else(|| "No sqlm.toml found in current or parent directories".to_string())
}

fn run_add(args: &[String]) -> ExitCode {
    if has_help_flag(args) {
        print_cmd_help("add", None, false);
        return ExitCode::SUCCESS;
    }

    let mut config_flag: Option<PathBuf> = None;
    let mut git_url: Option<String> = None;
    let mut tag: Option<String> = None;
    let mut path_dep: Option<String> = None;
    let mut registry_flag: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--config" | "-c" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    eprint_err("Missing value for --config");
                    return ExitCode::FAILURE;
                };
                config_flag = Some(PathBuf::from(val));
            }
            "--tag" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    eprint_err("Missing value for --tag");
                    return ExitCode::FAILURE;
                };
                tag = Some(val.clone());
            }
            "--path" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    eprint_err("Missing value for --path");
                    return ExitCode::FAILURE;
                };
                path_dep = Some(val.clone());
            }
            "--registry" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    eprint_err("Missing value for --registry");
                    return ExitCode::FAILURE;
                };
                registry_flag = Some(val.clone());
            }
            other if other.starts_with('-') => {
                eprint_err(&format!("Unknown flag '{other}'"));
                eprintln!("Run `sqlm add --help` for usage.");
                return ExitCode::FAILURE;
            }
            pos => {
                if git_url.is_none() {
                    git_url = Some(pos.to_string());
                } else {
                    eprint_err(&format!("Unexpected argument '{pos}'"));
                    return ExitCode::FAILURE;
                }
            }
        }
        i += 1;
    }

    let manifest = match find_manifest_path(config_flag.as_ref()) {
        Ok(p) => p,
        Err(msg) => {
            eprint_err(&msg);
            return ExitCode::FAILURE;
        }
    };

    let cache = packages_cache_dir();
    let result = if let Some(p) = path_dep {
        add_path_dependency_with_cache(&manifest, &p, &cache)
    } else {
        let Some(spec) = git_url else {
            eprint_err("Missing <name|git-url> (or pass --path <dir>)");
            eprintln!("Run `sqlm add --help` for usage.");
            return ExitCode::FAILURE;
        };
        if is_registry_package_name(&spec) {
            let registry = registry_flag.unwrap_or_else(default_registry_url);
            add_registry_dependency_with_cache(&manifest, &spec, tag.as_deref(), &registry, &cache)
        } else {
            let resolved_tag = match tag {
                Some(t) => t,
                None => match resolve_latest_semver_tag(&spec) {
                    Ok(t) => t,
                    Err(msg) => {
                        eprint_err(&msg);
                        return ExitCode::FAILURE;
                    }
                },
            };
            add_git_dependency_with_cache(&manifest, &spec, &resolved_tag, &cache)
        }
    };

    match result {
        Ok((res, diags)) => {
            if !diags.is_empty() {
                print_diagnostics(&diags);
            }
            if !res.unsafe_imports.is_empty() {
                eprintln!(
                    "{} package '{}' imports 'pg/unsafe' ({} file(s))",
                    Style::stderr().yellow("warning:"),
                    res.name,
                    res.unsafe_imports.len()
                );
            }
            let s = Style::stdout();
            println!(
                "{} Added {} {} ({})",
                s.bold_green("✓"),
                s.bold(&res.name),
                s.cyan(&res.version),
                s.dim(&res.spec_summary)
            );
            ExitCode::SUCCESS
        }
        Err(diags) => {
            print_diagnostics(&diags);
            ExitCode::FAILURE
        }
    }
}

fn run_remove(args: &[String]) -> ExitCode {
    if has_help_flag(args) {
        print_cmd_help("remove", None, false);
        return ExitCode::SUCCESS;
    }

    let mut config_flag: Option<PathBuf> = None;
    let mut dep_name: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--config" | "-c" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    eprint_err("Missing value for --config");
                    return ExitCode::FAILURE;
                };
                config_flag = Some(PathBuf::from(val));
            }
            other if other.starts_with('-') => {
                eprint_err(&format!("Unknown flag '{other}'"));
                return ExitCode::FAILURE;
            }
            pos => {
                if dep_name.is_none() {
                    dep_name = Some(pos.to_string());
                } else {
                    eprint_err(&format!("Unexpected argument '{pos}'"));
                    return ExitCode::FAILURE;
                }
            }
        }
        i += 1;
    }

    let Some(name) = dep_name else {
        eprint_err("Missing dependency <name>");
        eprintln!("Run `sqlm remove --help` for usage.");
        return ExitCode::FAILURE;
    };
    let manifest = match find_manifest_path(config_flag.as_ref()) {
        Ok(p) => p,
        Err(msg) => {
            eprint_err(&msg);
            return ExitCode::FAILURE;
        }
    };

    match remove_dependency_with_cache(&manifest, &name, &packages_cache_dir()) {
        Ok((res, diags)) => {
            if !diags.is_empty() {
                print_diagnostics(&diags);
            }
            let s = Style::stdout();
            println!("{} Removed {}", s.bold_green("✓"), s.bold(&res.name));
            ExitCode::SUCCESS
        }
        Err(diags) => {
            print_diagnostics(&diags);
            ExitCode::FAILURE
        }
    }
}

fn run_update(args: &[String]) -> ExitCode {
    if has_help_flag(args) {
        print_cmd_help("update", None, false);
        return ExitCode::SUCCESS;
    }

    let mut config_flag: Option<PathBuf> = None;
    let mut dep_name: Option<String> = None;
    let mut new_tag: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--config" | "-c" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    eprint_err("Missing value for --config");
                    return ExitCode::FAILURE;
                };
                config_flag = Some(PathBuf::from(val));
            }
            "--tag" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    eprint_err("Missing value for --tag");
                    return ExitCode::FAILURE;
                };
                new_tag = Some(val.clone());
            }
            other if other.starts_with('-') => {
                eprint_err(&format!("Unknown flag '{other}'"));
                return ExitCode::FAILURE;
            }
            pos => {
                if dep_name.is_none() {
                    dep_name = Some(pos.to_string());
                } else {
                    eprint_err(&format!("Unexpected argument '{pos}'"));
                    return ExitCode::FAILURE;
                }
            }
        }
        i += 1;
    }

    let Some(name) = dep_name else {
        eprint_err("Missing dependency <name>");
        eprintln!("Run `sqlm update --help` for usage.");
        return ExitCode::FAILURE;
    };
    let manifest = match find_manifest_path(config_flag.as_ref()) {
        Ok(p) => p,
        Err(msg) => {
            eprint_err(&msg);
            return ExitCode::FAILURE;
        }
    };
    let tag = match new_tag {
        Some(t) => t,
        None => match resolve_latest_tag_for_dependency(&manifest, &name) {
            Ok(t) => t,
            Err(diags) => {
                print_diagnostics(&diags);
                return ExitCode::FAILURE;
            }
        },
    };

    match update_dependency_with_cache(&manifest, &name, &tag, &packages_cache_dir()) {
        Ok((res, diags)) => {
            if !diags.is_empty() {
                print_diagnostics(&diags);
            }
            if !res.unsafe_imports.is_empty() {
                eprintln!(
                    "{} updated package '{}' imports 'pg/unsafe' ({} file(s))",
                    Style::stderr().yellow("warning:"),
                    res.name,
                    res.unsafe_imports.len()
                );
            }
            let s = Style::stdout();
            println!(
                "{} Updated {} ({} -> {}, version {})",
                s.bold_green("✓"),
                s.bold(&res.name),
                s.dim(&res.old_tag),
                s.cyan(&res.new_tag),
                res.version
            );
            ExitCode::SUCCESS
        }
        Err(diags) => {
            print_diagnostics(&diags);
            ExitCode::FAILURE
        }
    }
}

fn run_tree(args: &[String]) -> ExitCode {
    if has_help_flag(args) {
        print_cmd_help("tree", None, false);
        return ExitCode::SUCCESS;
    }

    let mut config_flag: Option<PathBuf> = None;
    let mut schema_flag: Option<PathBuf> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--config" | "-c" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    eprint_err("Missing value for --config");
                    return ExitCode::FAILURE;
                };
                config_flag = Some(PathBuf::from(val));
            }
            "--schema" | "-s" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    eprint_err("Missing value for --schema");
                    return ExitCode::FAILURE;
                };
                schema_flag = Some(PathBuf::from(val));
            }
            other => {
                eprint_err(&format!("Unknown argument '{other}'"));
                return ExitCode::FAILURE;
            }
        }
        i += 1;
    }

    let cfg = match load_optional_config(config_flag.as_ref()) {
        Ok(Some(c)) => c,
        Ok(None) => {
            eprint_err("No sqlm.toml found in current or parent directories");
            return ExitCode::FAILURE;
        }
        Err(msg) => {
            eprint_err(&msg);
            return ExitCode::FAILURE;
        }
    };

    let schema_path = schema_flag.unwrap_or_else(|| cfg.schema_path());
    let schema = if schema_path.exists() {
        match load_schema(&schema_path) {
            Ok(s) => s,
            Err(diags) => {
                print_diagnostics(&diags);
                return ExitCode::FAILURE;
            }
        }
    } else {
        sqlm::Schema::default()
    };

    let (project, _diags) = resolve_project_with_options(
        &[],
        schema,
        Some(&cfg),
        &HashMap::new(),
        FetchPolicy::AutoFetch,
    );

    let s = Style::stdout();
    let root_pkg = &project.packages[0];
    let root_label = match &root_pkg.meta {
        Some(m) => format!("{} v{}", m.name, m.version),
        None => cfg
            .root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "<project>".to_string()),
    };
    let pg_label = match project.active_pg_major {
        Some(m) => format!("{} {m}", cfg.dialect),
        None => cfg.dialect.clone(),
    };
    println!("{} {}", s.bold(&root_label), s.dim(&format!("[{pg_label}]")));

    fn print_pkg_children(
        project: &ResolvedProject,
        pkg_id: sqlm::PackageId,
        prefix: &str,
        s: Style,
    ) {
        let pkg = &project.packages[pkg_id.0];
        let reqs: Vec<&String> = pkg.required_tables.keys().collect();
        let deps: Vec<(&String, &sqlm::resolver::DepTarget)> = pkg.deps.iter().collect();
        let total = reqs.len() + deps.len();
        let mut idx = 0usize;

        for req_name in reqs {
            idx += 1;
            let branch = if idx == total { "└── " } else { "├── " };
            let binding = match project.resolved_bindings.get(&(pkg_id, req_name.clone())) {
                Some(phys) if phys == req_name => format!("{} (matched)", s.green(phys)),
                Some(phys) => format!("-> {}", s.cyan(phys)),
                None if pkg.is_dependency => s.bold_red("(unbound)"),
                None => s.dim("(unbound)"),
            };
            println!(
                "{prefix}{branch}{} {} {}",
                s.yellow("requires"),
                req_name,
                binding
            );
        }

        for (dep_key, target) in deps {
            idx += 1;
            let is_last = idx == total;
            let branch = if is_last { "└── " } else { "├── " };
            let child_prefix = if is_last {
                format!("{prefix}    ")
            } else {
                format!("{prefix}│   ")
            };
            match target {
                sqlm::resolver::DepTarget::Package(child_id) => {
                    let child = &project.packages[child_id.0];
                    let ver = child
                        .meta
                        .as_ref()
                        .map(|m| format!("v{}", m.version))
                        .unwrap_or_default();
                    println!(
                        "{prefix}{branch}{} {}",
                        s.bold_cyan(dep_key),
                        s.dim(&ver)
                    );
                    print_pkg_children(project, *child_id, &child_prefix, s);
                }
                sqlm::resolver::DepTarget::NotCachedGit { git, tag } => {
                    println!(
                        "{prefix}{branch}{} {}",
                        s.bold_cyan(dep_key),
                        s.yellow(&format!("(not cached: {git} @ {tag})"))
                    );
                }
                sqlm::resolver::DepTarget::Failed => {
                    println!(
                        "{prefix}{branch}{} {}",
                        s.bold_cyan(dep_key),
                        s.bold_red("(failed to load)")
                    );
                }
            }
        }
    }

    print_pkg_children(&project, sqlm::PackageId(0), "", s);
    ExitCode::SUCCESS
}

fn parse_args(
    args: &[String],
) -> Result<(PathBuf, Option<PathBuf>, Vec<PathBuf>, Option<ProjectConfig>), String> {
    let mut config_flag: Option<PathBuf> = None;
    let mut schema: Option<PathBuf> = None;
    let mut out_dir: Option<PathBuf> = None;
    let mut inputs: Vec<PathBuf> = Vec::new();

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--config" | "-c" => {
                i += 1;
                let val = args.get(i).ok_or("--config requires a path")?;
                config_flag = Some(PathBuf::from(val));
            }
            "--schema" | "-s" => {
                i += 1;
                let val = args.get(i).ok_or("--schema requires a path")?;
                schema = Some(PathBuf::from(val));
            }
            "--out-dir" | "-o" => {
                i += 1;
                let val = args.get(i).ok_or("--out-dir requires a path")?;
                out_dir = Some(PathBuf::from(val));
            }
            other if other.starts_with('-') => {
                return Err(format!("Unknown flag '{other}'"));
            }
            path => inputs.push(PathBuf::from(path)),
        }
        i += 1;
    }

    let cfg = load_optional_config(config_flag.as_ref())?;
    let schema = schema
        .or_else(|| cfg.as_ref().map(ProjectConfig::schema_path))
        .unwrap_or_else(default_schema_path);
    let out_dir = out_dir.or_else(|| {
        cfg.as_ref()
            .and_then(|c| c.out_dir.as_ref().map(|d| c.resolve_path(d)))
    });
    if inputs.is_empty() {
        if let Some(c) = &cfg {
            inputs = c.source_paths();
        }
    }
    if inputs.is_empty() {
        return Err("No .sqlm input files specified (and no sqlm.toml found)".to_string());
    }
    Ok((schema, out_dir, inputs, cfg))
}

fn run_check(args: &[String]) -> ExitCode {
    if has_help_flag(args) {
        print_cmd_help("check", None, false);
        return ExitCode::SUCCESS;
    }

    let (schema_path, _, raw_inputs, cfg) = match parse_args(args) {
        Ok(v) => v,
        Err(msg) => {
            eprint_err(&msg);
            eprintln!("Run `sqlm check --help` for usage.");
            return ExitCode::FAILURE;
        }
    };

    let explicit_schema = args.iter().any(|a| a == "--schema" || a == "-s");
    let schema = if !explicit_schema
        && !schema_path.exists()
        && cfg.as_ref().is_some_and(|c| c.is_package())
    {
        sqlm::Schema::default()
    } else {
        match load_schema(&schema_path) {
            Ok(s) => s,
            Err(diags) => {
                print_diagnostics(&diags);
                return ExitCode::FAILURE;
            }
        }
    };

    let files = match collect_sqlm_files_checked(&raw_inputs) {
        Ok(files) => files,
        Err(msg) => {
            eprint_err(&msg);
            return ExitCode::FAILURE;
        }
    };
    let Some(project) = resolve_or_report(&files, schema, cfg.as_ref()) else {
        return ExitCode::FAILURE;
    };

    let mut checker = TypeChecker::new(&project);
    match checker.check_all() {
        Ok(sigs) => {
            let mut entries: Vec<_> = sigs.into_iter().collect();
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            for ((path, _), sig) in entries {
                let fname = path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy();
                println!("{fname}: {}", sig.format());
            }
            ExitCode::SUCCESS
        }
        Err(diags) => {
            print_diagnostics(&diags);
            ExitCode::FAILURE
        }
    }
}

fn run_build(args: &[String]) -> ExitCode {
    if has_help_flag(args) {
        print_cmd_help("build", None, false);
        return ExitCode::SUCCESS;
    }

    let (schema_path, out_dir, raw_inputs, cfg) = match parse_args(args) {
        Ok(v) => v,
        Err(msg) => {
            eprint_err(&msg);
            eprintln!("Run `sqlm build --help` for usage.");
            return ExitCode::FAILURE;
        }
    };

    let explicit_schema = args.iter().any(|a| a == "--schema" || a == "-s");
    let schema = if !explicit_schema
        && !schema_path.exists()
        && cfg.as_ref().is_some_and(|c| c.is_package())
    {
        sqlm::Schema::default()
    } else {
        match load_schema(&schema_path) {
            Ok(s) => s,
            Err(diags) => {
                print_diagnostics(&diags);
                return ExitCode::FAILURE;
            }
        }
    };

    let files = match collect_sqlm_files_checked(&raw_inputs) {
        Ok(files) => files,
        Err(msg) => {
            eprint_err(&msg);
            return ExitCode::FAILURE;
        }
    };
    let Some(project) = resolve_or_report(&files, schema, cfg.as_ref()) else {
        return ExitCode::FAILURE;
    };

    let compiler = Compiler::new(&project);
    let compiled = match compiler.compile_all() {
        Ok(c) => c,
        Err(diags) => {
            print_diagnostics(&diags);
            return ExitCode::FAILURE;
        }
    };

    if let Some(dir) = out_dir {
        if let Err(e) = std::fs::create_dir_all(&dir) {
            eprintln!("error: failed to create '{}': {e}", dir.display());
            return ExitCode::FAILURE;
        }
        for entry in compiled {
            let out_path = dir.join(format!("{}.sql", entry.name));
            let content = format!("{};\n", entry.sql);
            if let Err(e) = std::fs::write(&out_path, content) {
                eprintln!("error: failed to write '{}': {e}", out_path.display());
                return ExitCode::FAILURE;
            }
            println!("wrote {}", out_path.display());
        }
    } else {
        for entry in compiled {
            println!("-- {}: {}", entry.name, entry.signature.format());
            println!("{};\n", entry.sql);
        }
    }

    ExitCode::SUCCESS
}

fn write_file_creating_parents(path: &PathBuf, content: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create '{}': {e}", parent.display()))?;
        }
    }
    std::fs::write(path, content)
        .map_err(|e| format!("failed to write '{}': {e}", path.display()))
}

fn run_gen(args: &[String]) -> ExitCode {
    if has_help_flag(args) {
        print_cmd_help("gen", None, false);
        return ExitCode::SUCCESS;
    }

    let mut config_flag: Option<PathBuf> = None;
    let mut schema_path: Option<PathBuf> = None;
    let mut lang: Option<String> = None;
    let mut driver: Option<String> = None;
    let mut out_file: Option<PathBuf> = None;
    let mut overrides: HashMap<String, String> = HashMap::new();
    let mut raw_inputs: Vec<PathBuf> = Vec::new();

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--config" | "-c" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    eprintln!("error: --config requires a path");
                    return ExitCode::FAILURE;
                };
                config_flag = Some(PathBuf::from(val));
            }
            "--schema" | "-s" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    eprintln!("error: --schema requires a path");
                    return ExitCode::FAILURE;
                };
                schema_path = Some(PathBuf::from(val));
            }
            "--lang" | "-l" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    eprintln!("error: --lang requires a value");
                    return ExitCode::FAILURE;
                };
                lang = Some(val.clone());
            }
            "--driver" | "-d" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    eprintln!("error: --driver requires a value");
                    return ExitCode::FAILURE;
                };
                driver = Some(val.clone());
            }
            "--out" | "-o" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    eprintln!("error: --out requires a file path");
                    return ExitCode::FAILURE;
                };
                out_file = Some(PathBuf::from(val));
            }
            "--type-override" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    eprintln!("error: --type-override requires pg_type=target_type");
                    return ExitCode::FAILURE;
                };
                let Some((k, v)) = val.split_once('=') else {
                    eprintln!("error: invalid --type-override '{val}' (expected pg_type=target_type)");
                    return ExitCode::FAILURE;
                };
                overrides.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
            }
            other if other.starts_with('-') => {
                eprint_err(&format!("unknown flag '{other}'"));
                eprintln!("Run `sqlm gen --help` for usage.");
                return ExitCode::FAILURE;
            }
            path => raw_inputs.push(PathBuf::from(path)),
        }
        i += 1;
    }

    let cfg = match load_optional_config(config_flag.as_ref()) {
        Ok(c) => c,
        Err(msg) => {
            eprint_err(&msg);
            return ExitCode::FAILURE;
        }
    };

    if raw_inputs.is_empty() {
        if let Some(c) = &cfg {
            raw_inputs = c.source_paths();
        }
    }
    if raw_inputs.is_empty() {
        eprint_err("no .sqlm input files specified (and no sqlm.toml found)");
        eprintln!("Run `sqlm gen --help` for usage.");
        return ExitCode::FAILURE;
    }

    let schema_path = schema_path
        .or_else(|| cfg.as_ref().map(ProjectConfig::schema_path))
        .unwrap_or_else(default_schema_path);
    let explicit_schema = args.iter().any(|a| a == "--schema" || a == "-s");
    let schema = if !explicit_schema
        && !schema_path.exists()
        && cfg.as_ref().is_some_and(|c| c.is_package())
    {
        sqlm::Schema::default()
    } else {
        match load_schema(&schema_path) {
            Ok(s) => s,
            Err(diags) => {
                print_diagnostics(&diags);
                return ExitCode::FAILURE;
            }
        }
    };

    let files = match collect_sqlm_files_checked(&raw_inputs) {
        Ok(files) => files,
        Err(msg) => {
            eprint_err(&msg);
            return ExitCode::FAILURE;
        }
    };
    let Some(project) = resolve_or_report(&files, schema, cfg.as_ref()) else {
        return ExitCode::FAILURE;
    };

    let compiler = Compiler::new(&project);
    let compiled = match compiler.compile_all() {
        Ok(c) => c,
        Err(diags) => {
            print_diagnostics(&diags);
            return ExitCode::FAILURE;
        }
    };

    // If --lang is omitted, run all [[gen]] targets from sqlm.toml
    if lang.is_none() {
        let Some(c) = &cfg else {
            eprint_err("--lang <python|typescript> is required when no sqlm.toml is present");
            eprintln!("Run `sqlm gen --help` for usage.");
            return ExitCode::FAILURE;
        };
        if c.gen_targets.is_empty() {
            eprintln!("error: no [[gen]] targets configured in sqlm.toml");
            return ExitCode::FAILURE;
        }
        for target_cfg in &c.gen_targets {
            let target = match target_cfg.target_lang() {
                Ok(t) => t,
                Err(msg) => {
                    eprintln!("error: {msg}");
                    return ExitCode::FAILURE;
                }
            };
            let mut merged_overrides = target_cfg.type_overrides.clone();
            merged_overrides.extend(overrides.clone());
            let opts = CodegenOptions {
                lang: target,
                type_overrides: merged_overrides,
                extern_types: project.extern_types.clone(),
            };
            let code = match generate(&compiled, &opts) {
                Ok(code) => code,
                Err(diags) => {
                    print_diagnostics(&diags);
                    return ExitCode::FAILURE;
                }
            };
            let out_path = c.resolve_path(&target_cfg.out);
            if let Err(msg) = write_file_creating_parents(&out_path, &code) {
                eprintln!("error: {msg}");
                return ExitCode::FAILURE;
            }
            println!("wrote {}", out_path.display());
        }
        return ExitCode::SUCCESS;
    }

    let target = match TargetLang::parse(lang.as_deref().unwrap(), driver.as_deref()) {
        Ok(t) => t,
        Err(msg) => {
            eprintln!("error: {msg}");
            return ExitCode::FAILURE;
        }
    };
    let opts = CodegenOptions {
        lang: target,
        type_overrides: overrides,
        extern_types: project.extern_types.clone(),
    };
    let code = match generate(&compiled, &opts) {
        Ok(c) => c,
        Err(diags) => {
            print_diagnostics(&diags);
            return ExitCode::FAILURE;
        }
    };

    if let Some(path) = out_file {
        if let Err(msg) = write_file_creating_parents(&path, &code) {
            eprintln!("error: {msg}");
            return ExitCode::FAILURE;
        }
        println!("wrote {}", path.display());
    } else {
        print!("{code}");
    }

    ExitCode::SUCCESS
}

fn execute_schema_pull(
    database_url: &str,
    source_label: &str,
    pg_schemas: Vec<String>,
    out_path: &Path,
) -> ExitCode {
    let opts = PullOptions {
        database_url: database_url.to_string(),
        schemas: pg_schemas,
    };
    let result = match pull_schema(&opts) {
        Ok(r) => r,
        Err(msg) => {
            eprintln!("error: {msg}");
            return ExitCode::FAILURE;
        }
    };
    if let Err(msg) = write_file_creating_parents(&out_path.to_path_buf(), &result.ddl) {
        eprintln!("error: {msg}");
        return ExitCode::FAILURE;
    }
    let s = Style::stdout();
    println!(
        "{} pulled {} table(s) ({} columns) from {} -> {}",
        s.bold_green("✓"),
        s.bold(&result.table_count.to_string()),
        result.column_count,
        s.dim(source_label),
        s.cyan(&out_path.display().to_string())
    );
    ExitCode::SUCCESS
}

fn run_schema(args: &[String]) -> ExitCode {
    let Some(sub) = args.first().map(String::as_str) else {
        print_cmd_help("schema", None, true);
        return ExitCode::FAILURE;
    };
    if sub == "-h" || sub == "--help" {
        print_cmd_help("schema", None, false);
        return ExitCode::SUCCESS;
    }
    if sub != "pull" {
        eprint_err(&format!(
            "unknown 'sqlm schema' subcommand '{sub}' (expected 'pull')"
        ));
        eprintln!("Run `sqlm schema --help` for usage.");
        return ExitCode::FAILURE;
    }
    if has_help_flag(&args[1..]) {
        print_cmd_help("schema", Some("pull"), false);
        return ExitCode::SUCCESS;
    }

    let mut config_flag: Option<PathBuf> = None;
    let mut explicit_url: Option<String> = None;
    let mut explicit_env: Option<String> = None;
    let mut explicit_out: Option<PathBuf> = None;
    let mut pg_schemas: Vec<String> = Vec::new();

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--config" | "-c" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    eprintln!("error: --config requires a path");
                    return ExitCode::FAILURE;
                };
                config_flag = Some(PathBuf::from(val));
            }
            "--database-url" | "-u" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    eprintln!("error: --database-url requires a Postgres URL");
                    return ExitCode::FAILURE;
                };
                explicit_url = Some(val.clone());
            }
            "--env" | "-e" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    eprintln!("error: --env requires an environment variable name");
                    return ExitCode::FAILURE;
                };
                explicit_env = Some(val.clone());
            }
            "--pg-schema" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    eprintln!("error: --pg-schema requires a Postgres schema name");
                    return ExitCode::FAILURE;
                };
                pg_schemas.push(val.clone());
            }
            "--out" | "-o" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    eprintln!("error: --out requires a file path");
                    return ExitCode::FAILURE;
                };
                explicit_out = Some(PathBuf::from(val));
            }
            other => {
                eprint_err(&format!("unknown argument '{other}'"));
                eprintln!("Run `sqlm schema pull --help` for usage.");
                return ExitCode::FAILURE;
            }
        }
        i += 1;
    }

    let cfg = match load_optional_config(config_flag.as_ref()) {
        Ok(c) => c,
        Err(msg) => {
            eprintln!("error: {msg}");
            return ExitCode::FAILURE;
        }
    };

    let cwd = match std::env::current_dir() {
        Ok(d) => d,
        Err(e) => {
            eprintln!("error: failed to get cwd: {e}");
            return ExitCode::FAILURE;
        }
    };

    let env_var_name = explicit_env
        .as_deref()
        .or_else(|| cfg.as_ref().map(ProjectConfig::database_url_env_name))
        .unwrap_or("DATABASE_URL");

    let mut search_dirs: Vec<&Path> = Vec::new();
    if let Some(c) = &cfg {
        search_dirs.push(c.root.as_path());
    }
    search_dirs.push(cwd.as_path());

    let (db_url, source_label) =
        match resolve_database_url(explicit_url.as_deref(), env_var_name, &search_dirs) {
            Ok(v) => v,
            Err(msg) => {
                eprintln!("error: {msg}");
                return ExitCode::FAILURE;
            }
        };

    let out_path = explicit_out
        .or_else(|| cfg.as_ref().map(ProjectConfig::schema_path))
        .unwrap_or_else(|| PathBuf::from(".sqlm/schema.sql"));

    execute_schema_pull(&db_url, &source_label, pg_schemas, &out_path)
}

fn run_init(args: &[String]) -> ExitCode {
    if has_help_flag(args) {
        print_cmd_help("init", None, false);
        return ExitCode::SUCCESS;
    }

    let mut yes = false;
    let mut force = false;
    let mut should_pull_flag = false;
    let mut schema_flag: Option<PathBuf> = None;
    let mut db_env_flag: Option<String> = None;
    let mut sources_flag: Option<String> = None;
    let mut lang_flag: Option<String> = None;
    let mut driver_flag: Option<String> = None;
    let mut out_flag: Option<String> = None;
    let mut explicit_url: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--yes" | "-y" => yes = true,
            "--force" | "-f" => force = true,
            "--pull" => should_pull_flag = true,
            "--schema" | "-s" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    eprintln!("error: --schema requires a path");
                    return ExitCode::FAILURE;
                };
                schema_flag = Some(PathBuf::from(val));
            }
            "--database-url-env" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    eprintln!("error: --database-url-env requires an env var name");
                    return ExitCode::FAILURE;
                };
                db_env_flag = Some(val.clone());
            }
            "--database-url" | "-u" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    eprintln!("error: --database-url requires a Postgres URL");
                    return ExitCode::FAILURE;
                };
                explicit_url = Some(val.clone());
            }
            "--sources" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    eprintln!("error: --sources requires a directory");
                    return ExitCode::FAILURE;
                };
                sources_flag = Some(val.clone());
            }
            "--lang" | "-l" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    eprintln!("error: --lang requires python or typescript");
                    return ExitCode::FAILURE;
                };
                lang_flag = Some(val.clone());
            }
            "--driver" | "-d" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    eprintln!("error: --driver requires asyncpg or pg");
                    return ExitCode::FAILURE;
                };
                driver_flag = Some(val.clone());
            }
            "--out" | "-o" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    eprintln!("error: --out requires a file path");
                    return ExitCode::FAILURE;
                };
                out_flag = Some(val.clone());
            }
            other => {
                eprint_err(&format!("unknown argument '{other}'"));
                eprintln!("Run `sqlm init --help` for usage.");
                return ExitCode::FAILURE;
            }
        }
        i += 1;
    }

    let cwd = match std::env::current_dir() {
        Ok(d) => d,
        Err(e) => {
            eprintln!("error: failed to get cwd: {e}");
            return ExitCode::FAILURE;
        }
    };

    let config_path = cwd.join("sqlm.toml");
    if config_path.exists() && !force {
        eprintln!(
            "error: {} already exists (pass --force to overwrite)",
            config_path.display()
        );
        return ExitCode::FAILURE;
    }

    let mut defaults = detect_defaults(&cwd);
    if let Some(s) = schema_flag {
        defaults.schema = s;
    }
    if let Some(e) = db_env_flag {
        defaults.database_url_env = Some(e);
    }
    if let Some(src) = sources_flag {
        defaults.sources = vec![src];
    }
    if let Some(lang) = lang_flag {
        let lower = lang.to_ascii_lowercase();
        if lower == "none" {
            defaults.gen_lang = None;
            defaults.gen_driver = None;
            defaults.gen_out = None;
        } else {
            let (norm_lang, default_driver, default_out) = match lower.as_str() {
                "python" | "py" => ("python", "asyncpg", "src/db/queries.py"),
                "typescript" | "ts" => ("typescript", "pg", "src/db/queries.ts"),
                other => {
                    eprintln!("error: unsupported --lang '{other}' (expected python, typescript, or none)");
                    return ExitCode::FAILURE;
                }
            };
            defaults.gen_lang = Some(norm_lang.to_string());
            defaults.gen_driver = Some(driver_flag.unwrap_or_else(|| default_driver.to_string()));
            defaults.gen_out = Some(out_flag.unwrap_or_else(|| default_out.to_string()));
        }
    } else if let Some(out) = out_flag {
        defaults.gen_out = Some(out);
    }

    let (opts, prompt_pull) = if !yes && sqlm::init::is_interactive() {
        match sqlm::init::prompt_init_options(&cwd, defaults) {
            Ok(res) => res,
            Err(e) => {
                eprintln!("error: failed to read input: {e}");
                return ExitCode::FAILURE;
            }
        }
    } else {
        (defaults, false)
    };

    let rel_display = |p: &Path| -> String {
        let stripped = p.strip_prefix(&cwd).unwrap_or(p);
        let raw = stripped.to_string_lossy().replace('\\', "/");
        raw.strip_prefix("./").unwrap_or(&raw).to_string()
    };

    let toml_content = render_sqlm_toml(&opts);
    if let Err(e) = std::fs::write(&config_path, &toml_content) {
        eprint_err(&format!("failed to write {}: {e}", config_path.display()));
        return ExitCode::FAILURE;
    }
    let s = Style::stdout();
    println!(
        "{} wrote {} {}",
        s.bold_green("✓"),
        s.cyan(&rel_display(&config_path)),
        s.dim("(project configuration)")
    );

    let schema_out = if opts.schema.is_absolute() {
        opts.schema.clone()
    } else {
        cwd.join(&opts.schema)
    };

    let do_pull = should_pull_flag || prompt_pull;
    let pull_exit = if do_pull {
        let env_var = opts.database_url_env.as_deref().unwrap_or("DATABASE_URL");
        match resolve_database_url(explicit_url.as_deref(), env_var, &[cwd.as_path()]) {
            Ok((url, source_label)) => {
                Some(execute_schema_pull(&url, &source_label, Vec::new(), &schema_out))
            }
            Err(msg) => {
                eprint_err(&msg);
                return ExitCode::FAILURE;
            }
        }
    } else {
        // Always scaffold `.sqlm/schema.sql` with starter DDL comments when it does not exist yet
        // so users can define tables by hand even if they decline pulling from Postgres.
        if !schema_out.exists() {
            if let Err(msg) = write_file_creating_parents(&schema_out, render_starter_schema_sql()) {
                eprint_err(&msg);
                return ExitCode::FAILURE;
            }
            println!(
                "{} wrote {} {}",
                s.bold_green("✓"),
                s.cyan(&rel_display(&schema_out)),
                s.dim("(Postgres schema for type-checking)")
            );
        }
        None
    };

    // Ensure a starter example `.sqlm` file exists in the primary source directory
    // when no `.sqlm` files are present yet.
    if let Some(first_src) = opts.sources.first() {
        let src_dir = if first_src == "." {
            cwd.clone()
        } else {
            cwd.join(first_src)
        };
        let has_existing_sqlm =
            src_dir.is_dir() && !collect_sqlm_files(&[src_dir.clone()]).is_empty();
        if !has_existing_sqlm {
            let example_path = src_dir.join("example.sqlm");
            if !example_path.exists() {
                if let Err(msg) = write_file_creating_parents(&example_path, render_example_sqlm()) {
                    eprint_err(&msg);
                    return ExitCode::FAILURE;
                }
                println!(
                    "{} wrote {} {}",
                    s.bold_green("✓"),
                    s.cyan(&rel_display(&example_path)),
                    s.dim("(example query to get started)")
                );
            }
        }
    }

    if let Some(code) = pull_exit {
        return code;
    }

    if let Some(env_var) = &opts.database_url_env {
        println!(
            "\n{}\n  1. Set {}=postgres://... in your shell or .env {}\n  2. Run {} to populate {} (or edit it by hand)\n  3. Run {} to type-check your queries",
            s.bold_yellow("Next steps:"),
            s.bold(env_var),
            s.dim("(add .env to .gitignore)"),
            s.bold_cyan("sqlm schema pull"),
            s.cyan(&rel_display(&schema_out)),
            s.bold_cyan("sqlm check")
        );
    } else {
        println!(
            "\n{}\n  1. Add your CREATE TABLE definitions to {}\n  2. Run {} to type-check your queries",
            s.bold_yellow("Next steps:"),
            s.cyan(&rel_display(&schema_out)),
            s.bold_cyan("sqlm check")
        );
    }

    ExitCode::SUCCESS
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(cmd) = args.first().map(String::as_str) else {
        print_main_help(true);
        return ExitCode::FAILURE;
    };

    match cmd {
        "init" => run_init(&args[1..]),
        "add" => run_add(&args[1..]),
        "remove" => run_remove(&args[1..]),
        "update" => run_update(&args[1..]),
        "sync" => run_sync(&args[1..]),
        "tree" => run_tree(&args[1..]),
        "schema" => run_schema(&args[1..]),
        "check" => run_check(&args[1..]),
        "build" => run_build(&args[1..]),
        "gen" => run_gen(&args[1..]),
        "lsp" => {
            if has_help_flag(&args[1..]) {
                print_cmd_help("lsp", None, false);
                return ExitCode::SUCCESS;
            }
            let rt = tokio::runtime::Runtime::new().expect("failed to start tokio runtime");
            rt.block_on(sqlm::lsp::run_lsp_stdio());
            ExitCode::SUCCESS
        }
        "-V" | "--version" | "version" => {
            println!("sqlm {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        "-h" | "--help" => {
            print_main_help(false);
            ExitCode::SUCCESS
        }
        "help" => {
            if let Some(target) = args.get(1).map(String::as_str) {
                let sub = args.get(2).map(String::as_str);
                if print_cmd_help(target, sub, false) {
                    return ExitCode::SUCCESS;
                }
                eprint_err(&format!("unknown command '{target}'"));
                print_main_help(true);
                return ExitCode::FAILURE;
            }
            print_main_help(false);
            ExitCode::SUCCESS
        }
        other => {
            eprint_err(&format!("unknown subcommand '{other}'"));
            print_main_help(true);
            ExitCode::FAILURE
        }
    }
}
