use std::io::{self, BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};

use crate::config::resolve_database_url;
use crate::term::Style;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InitOptions {
    pub schema: PathBuf,
    pub database_url_env: Option<String>,
    pub sources: Vec<String>,
    pub out_dir: Option<String>,
    pub gen_lang: Option<String>,
    pub gen_driver: Option<String>,
    pub gen_out: Option<String>,
}

/// Inspect `dir` to pick smart defaults for `sqlm init`.
pub fn detect_defaults(dir: &Path) -> InitOptions {
    let has_dot_sqlm_schema = dir.join(".sqlm").join("schema.sql").is_file();
    let has_root_schema = dir.join("schema.sql").is_file();

    let (schema, database_url_env) = if has_dot_sqlm_schema || !has_root_schema {
        (
            PathBuf::from(".sqlm/schema.sql"),
            Some("DATABASE_URL".to_string()),
        )
    } else {
        (PathBuf::from("schema.sql"), None)
    };

    let sources = if dir.join("sql").is_dir() {
        vec!["sql".to_string()]
    } else if dir.join("queries").is_dir() {
        vec!["queries".to_string()]
    } else {
        vec!["sql".to_string()]
    };

    let (gen_lang, gen_driver, gen_out) = if dir.join("pyproject.toml").is_file() {
        (
            Some("python".to_string()),
            Some("asyncpg".to_string()),
            Some("src/db/queries.py".to_string()),
        )
    } else if dir.join("package.json").is_file() {
        (
            Some("typescript".to_string()),
            Some("pg".to_string()),
            Some("src/db/queries.ts".to_string()),
        )
    } else {
        (None, None, None)
    };

    InitOptions {
        schema,
        database_url_env,
        sources,
        out_dir: None,
        gen_lang,
        gen_driver,
        gen_out,
    }
}

pub fn render_sqlm_toml(opts: &InitOptions) -> String {
    let mut out = String::new();
    let schema_str = opts.schema.to_string_lossy().replace('\\', "/");
    out.push_str(&format!("schema = \"{schema_str}\"\n"));
    out.push_str("dialect = \"postgres\"\n");
    if let Some(env_var) = &opts.database_url_env {
        out.push_str(&format!("database_url_env = \"{env_var}\"\n"));
    }
    let sources_list = opts
        .sources
        .iter()
        .map(|s| format!("\"{}\"", s.replace('\\', "/")))
        .collect::<Vec<_>>()
        .join(", ");
    out.push_str(&format!("sources = [{sources_list}]\n"));

    if let Some(out_dir) = &opts.out_dir {
        out.push_str(&format!("out_dir = \"{}\"\n", out_dir.replace('\\', "/")));
    }

    if let (Some(lang), Some(gen_out)) = (&opts.gen_lang, &opts.gen_out) {
        out.push_str("\n[[gen]]\n");
        out.push_str(&format!("lang = \"{lang}\"\n"));
        if let Some(driver) = &opts.gen_driver {
            out.push_str(&format!("driver = \"{driver}\"\n"));
        }
        out.push_str(&format!("out = \"{}\"\n", gen_out.replace('\\', "/")));
    }

    out
}

fn prompt_str(label: &str, default: &str) -> io::Result<String> {
    let s = Style::stdout();
    if default.is_empty() {
        print!("{} {}: ", s.bold_cyan("?"), s.bold(label));
    } else {
        print!(
            "{} {} {}: ",
            s.bold_cyan("?"),
            s.bold(label),
            s.dim(&format!("[{default}]"))
        );
    }
    io::stdout().flush()?;
    let mut line = String::new();
    io::stdin().lock().read_line(&mut line)?;
    let trimmed = line.trim();
    if trimmed.is_empty() {
        Ok(default.to_string())
    } else {
        Ok(trimmed.to_string())
    }
}

fn prompt_yes_no(label: &str, default_yes: bool) -> io::Result<bool> {
    let s = Style::stdout();
    let hint = if default_yes { "Y/n" } else { "y/N" };
    print!(
        "{} {} {}: ",
        s.bold_cyan("?"),
        s.bold(label),
        s.dim(&format!("[{hint}]"))
    );
    io::stdout().flush()?;
    let mut line = String::new();
    io::stdin().lock().read_line(&mut line)?;
    let trimmed = line.trim().to_ascii_lowercase();
    if trimmed.is_empty() {
        Ok(default_yes)
    } else {
        Ok(matches!(trimmed.as_str(), "y" | "yes"))
    }
}

pub fn is_interactive() -> bool {
    io::stdin().is_terminal() && io::stdout().is_terminal()
}

/// Prompt the user interactively to populate `InitOptions` and decide whether
/// to run `sqlm schema pull` immediately.
pub fn prompt_init_options(
    dir: &Path,
    defaults: InitOptions,
) -> io::Result<(InitOptions, bool)> {
    let s = Style::stdout();
    println!(
        "{} {}\n",
        s.bold_cyan("sqlm init"),
        s.dim(&format!("in {}", dir.display()))
    );

    let default_pull = defaults.database_url_env.is_some();
    let use_db_pull = prompt_yes_no(
        "Pull schema from a running Postgres database?",
        default_pull,
    )?;

    let (schema, database_url_env) = if use_db_pull {
        let env_default = defaults
            .database_url_env
            .as_deref()
            .unwrap_or("DATABASE_URL");
        let env_var = prompt_str("Environment variable for Postgres URL", env_default)?;
        let schema_default = ".sqlm/schema.sql";
        let schema_str = prompt_str("Output path for pulled schema", schema_default)?;
        (PathBuf::from(schema_str), Some(env_var))
    } else {
        let schema_default = if dir.join("schema.sql").is_file() {
            "schema.sql"
        } else {
            defaults.schema.to_str().unwrap_or("schema.sql")
        };
        let schema_str = prompt_str("Path to schema.sql", schema_default)?;
        (PathBuf::from(schema_str), None)
    };

    let sources_default = defaults
        .sources
        .first()
        .map(String::as_str)
        .unwrap_or("sql");
    let sources_str = prompt_str("Directory for .sqlm files", sources_default)?;
    let sources = vec![sources_str];

    let default_lang = defaults.gen_lang.as_deref().unwrap_or("none");
    let lang_choice = prompt_str(
        "Codegen target (none / python / typescript)",
        default_lang,
    )?
    .to_ascii_lowercase();

    let (gen_lang, gen_driver, gen_out) = match lang_choice.as_str() {
        "python" | "py" => {
            let out_default = defaults
                .gen_out
                .as_deref()
                .filter(|p| p.ends_with(".py"))
                .unwrap_or("src/db/queries.py");
            let out = prompt_str("Generated Python module path", out_default)?;
            (
                Some("python".to_string()),
                Some("asyncpg".to_string()),
                Some(out),
            )
        }
        "typescript" | "ts" => {
            let out_default = defaults
                .gen_out
                .as_deref()
                .filter(|p| p.ends_with(".ts"))
                .unwrap_or("src/db/queries.ts");
            let out = prompt_str("Generated TypeScript module path", out_default)?;
            (
                Some("typescript".to_string()),
                Some("pg".to_string()),
                Some(out),
            )
        }
        _ => (None, None, None),
    };

    let should_pull = if let Some(env_var) = &database_url_env {
        if resolve_database_url(None, env_var, &[dir]).is_ok() {
            prompt_yes_no(
                &format!("Found {env_var}. Pull schema now into {}?", schema.display()),
                true,
            )?
        } else {
            false
        }
    } else {
        false
    };

    Ok((
        InitOptions {
            schema,
            database_url_env,
            sources,
            out_dir: defaults.out_dir,
            gen_lang,
            gen_driver,
            gen_out,
        },
        should_pull,
    ))
}
