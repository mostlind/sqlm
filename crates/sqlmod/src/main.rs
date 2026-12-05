use std::collections::HashMap;
use std::path::PathBuf;
use std::process::ExitCode;

use sqlmod::{
    CodegenOptions, Compiler, Diagnostic, ProjectConfig, TargetLang, TypeChecker, find_config,
    generate, load_config, load_schema, resolve_project,
};

fn usage() {
    eprintln!("Usage:");
    eprintln!("  sqlmod check [--config <sqlmod.toml>] [--schema <schema.sql>] [<file.sqlm>...]");
    eprintln!("  sqlmod build [--config <sqlmod.toml>] [--schema <schema.sql>] [--out-dir <dir>] [<file.sqlm>...]");
    eprintln!("  sqlmod gen [--config <sqlmod.toml>] [--schema <schema.sql>] [--lang <python|typescript>] [--driver <asyncpg|pg>] [--out <file>] [<file.sqlm>...]");
    eprintln!("  sqlmod lsp");
    eprintln!("  sqlmod --version");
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

fn collect_sqlm_files(inputs: &[PathBuf]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for p in inputs {
        if p.is_dir() {
            if let Ok(entries) = std::fs::read_dir(p) {
                let mut children: Vec<PathBuf> =
                    entries.flatten().map(|e| e.path()).collect();
                children.sort();
                out.extend(collect_sqlm_files(&children));
            }
        } else if p.extension().is_some_and(|e| e == "sqlm") {
            out.push(p.clone());
        }
    }
    out
}

fn print_diagnostics(diags: &[Diagnostic]) {
    for d in diags {
        if let Some(path) = &d.path {
            if let Ok(src) = std::fs::read_to_string(path) {
                eprintln!("error: {}", d.format_with_source(&src));
                continue;
            }
        }
        eprintln!("error: {d}");
    }
}

fn parse_args(args: &[String]) -> Result<(PathBuf, Option<PathBuf>, Vec<PathBuf>), String> {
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
        .unwrap_or_else(|| PathBuf::from("schema.sql"));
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
        return Err("No .sqlm input files specified (and no sqlmod.toml found)".to_string());
    }
    Ok((schema, out_dir, inputs))
}

fn run_check(args: &[String]) -> ExitCode {
    let (schema_path, _, raw_inputs) = match parse_args(args) {
        Ok(v) => v,
        Err(msg) => {
            eprintln!("error: {msg}");
            usage();
            return ExitCode::FAILURE;
        }
    };

    let schema = match load_schema(&schema_path) {
        Ok(s) => s,
        Err(diags) => {
            print_diagnostics(&diags);
            return ExitCode::FAILURE;
        }
    };

    let files = collect_sqlm_files(&raw_inputs);
    let project = match resolve_project(&files, schema) {
        Ok(p) => p,
        Err(diags) => {
            print_diagnostics(&diags);
            return ExitCode::FAILURE;
        }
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
    let (schema_path, out_dir, raw_inputs) = match parse_args(args) {
        Ok(v) => v,
        Err(msg) => {
            eprintln!("error: {msg}");
            usage();
            return ExitCode::FAILURE;
        }
    };

    let schema = match load_schema(&schema_path) {
        Ok(s) => s,
        Err(diags) => {
            print_diagnostics(&diags);
            return ExitCode::FAILURE;
        }
    };

    let files = collect_sqlm_files(&raw_inputs);
    let project = match resolve_project(&files, schema) {
        Ok(p) => p,
        Err(diags) => {
            print_diagnostics(&diags);
            return ExitCode::FAILURE;
        }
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
                eprintln!("error: unknown flag '{other}'");
                usage();
                return ExitCode::FAILURE;
            }
            path => raw_inputs.push(PathBuf::from(path)),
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

    if raw_inputs.is_empty() {
        if let Some(c) = &cfg {
            raw_inputs = c.source_paths();
        }
    }
    if raw_inputs.is_empty() {
        eprintln!("error: no .sqlm input files specified (and no sqlmod.toml found)");
        usage();
        return ExitCode::FAILURE;
    }

    let schema_path = schema_path
        .or_else(|| cfg.as_ref().map(ProjectConfig::schema_path))
        .unwrap_or_else(|| PathBuf::from("schema.sql"));
    let schema = match load_schema(&schema_path) {
        Ok(s) => s,
        Err(diags) => {
            print_diagnostics(&diags);
            return ExitCode::FAILURE;
        }
    };

    let files = collect_sqlm_files(&raw_inputs);
    let project = match resolve_project(&files, schema) {
        Ok(p) => p,
        Err(diags) => {
            print_diagnostics(&diags);
            return ExitCode::FAILURE;
        }
    };

    let compiler = Compiler::new(&project);
    let compiled = match compiler.compile_all() {
        Ok(c) => c,
        Err(diags) => {
            print_diagnostics(&diags);
            return ExitCode::FAILURE;
        }
    };

    // If --lang is omitted, run all [[gen]] targets from sqlmod.toml
    if lang.is_none() {
        let Some(c) = &cfg else {
            eprintln!("error: --lang <python|typescript> is required when no sqlmod.toml is present");
            usage();
            return ExitCode::FAILURE;
        };
        if c.gen_targets.is_empty() {
            eprintln!("error: no [[gen]] targets configured in sqlmod.toml");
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

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(cmd) = args.first().map(String::as_str) else {
        usage();
        return ExitCode::FAILURE;
    };

    match cmd {
        "check" => run_check(&args[1..]),
        "build" => run_build(&args[1..]),
        "gen" => run_gen(&args[1..]),
        "lsp" => {
            let rt = tokio::runtime::Runtime::new().expect("failed to start tokio runtime");
            rt.block_on(sqlmod::lsp::run_lsp_stdio());
            ExitCode::SUCCESS
        }
        "-V" | "--version" | "version" => {
            println!("sqlmod {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        "-h" | "--help" | "help" => {
            usage();
            ExitCode::SUCCESS
        }
        other => {
            eprintln!("error: unknown subcommand '{other}'");
            usage();
            ExitCode::FAILURE
        }
    }
}
