//! Argument parsing and startup.
//!
//! Hand-rolled rather than pulled from a crate: the flag set is small, and a
//! parser is far easier to test than to argue about.

use crate::api::client::Client;
use crate::api::models::{self, ModelInfo};
use crate::tools::{sandbox::Sandbox, Policy};
use crate::ui::theme::Theme;
use std::path::PathBuf;

/// An error that ends the process, already phrased for the user.
#[derive(Debug)]
pub struct Fatal(pub String);

impl<E: std::fmt::Display> From<E> for Fatal {
    fn from(e: E) -> Fatal {
        Fatal(e.to_string())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Options {
    pub model: Option<String>,
    pub theme: Option<String>,
    pub policy: Policy,
    pub effort: Option<String>,
    pub root: Option<PathBuf>,
    /// One-shot mode: send this prompt, print the answer, exit.
    pub prompt: Option<String>,
    pub refresh_models: bool,
    pub list_models: bool,
    pub no_tools: bool,
    /// Render a sample transcript and exit. Needs no key and no network.
    pub demo: bool,
    pub help: bool,
    pub version: bool,
}

impl Default for Options {
    fn default() -> Options {
        Options {
            model: None,
            theme: None,
            // Asking before writes and shell commands is the only defensible
            // default for a tool that runs model-authored commands.
            policy: Policy::Ask,
            effort: None,
            root: None,
            prompt: None,
            refresh_models: false,
            list_models: false,
            no_tools: false,
            demo: false,
            help: false,
            version: false,
        }
    }
}

pub const USAGE: &str = "\
cc7 — a terminal assistant for the Anthropic API

usage:
  cc7 [options]                 start an interactive session
  cc7 -p \"question\"             answer once and exit
  cc7 --models                  list available models and exit

options:
  -p, --print <prompt>   one-shot mode; writes plain output when piped
  -m, --model <name>     model id or a prefix of one (default: best available)
  -e, --effort <level>   low | medium | high | xhigh | max
  -t, --theme <name>     vapor | matrix | ember | ice | mono
  -C, --root <dir>       session root for file tools (default: cwd)
      --trust            run tools without asking
      --read-only        refuse tools that write or run commands
      --no-tools         do not offer any tools to the model
      --models           list models and exit
      --refresh          re-fetch the model list, ignoring the cache
      --demo             preview the rendering and exit (no key, no network)
  -h, --help             this
  -V, --version          print the version

environment:
  ANTHROPIC_API_KEY      required (or put the key in ~/.config/cclient7/key)
  ANTHROPIC_BASE_URL     override the API endpoint
  CCLIENT7_MODEL         default model id
";

/// Parse command-line arguments.
///
/// Unknown flags are an error; a bare word is treated as a one-shot prompt so
/// `cc7 \"what is this repo\"` does the obvious thing.
pub fn parse<I: IntoIterator<Item = String>>(args: I) -> Result<Options, Fatal> {
    let mut o = Options::default();
    let mut it = args.into_iter().peekable();
    let mut free: Vec<String> = Vec::new();

    while let Some(arg) = it.next() {
        let mut want = |flag: &str| -> Result<String, Fatal> {
            it.next()
                .ok_or_else(|| Fatal(format!("{flag} needs a value")))
        };
        match arg.as_str() {
            "-h" | "--help" => o.help = true,
            "-V" | "--version" => o.version = true,
            "-p" | "--print" => o.prompt = Some(want("--print")?),
            "-m" | "--model" => o.model = Some(want("--model")?),
            "-e" | "--effort" => o.effort = Some(want("--effort")?),
            "-t" | "--theme" => o.theme = Some(want("--theme")?),
            "-C" | "--root" => o.root = Some(PathBuf::from(want("--root")?)),
            "--trust" => o.policy = Policy::Trust,
            "--read-only" => o.policy = Policy::ReadOnly,
            "--no-tools" => o.no_tools = true,
            "--models" => o.list_models = true,
            "--demo" => o.demo = true,
            "--refresh" => o.refresh_models = true,
            other if other.starts_with('-') && other.len() > 1 => {
                return Err(Fatal(format!("unknown option {other:?} — try --help")));
            }
            other => free.push(other.to_string()),
        }
    }

    if o.prompt.is_none() && !free.is_empty() {
        o.prompt = Some(free.join(" "));
    } else if !free.is_empty() {
        return Err(Fatal(format!("unexpected argument {:?}", free[0])));
    }

    if let Some(t) = &o.theme {
        if Theme::by_name(t).is_none() {
            return Err(Fatal(format!(
                "unknown theme {t:?} — available: {}",
                crate::ui::theme::THEMES
                    .iter()
                    .map(|t| t.name)
                    .collect::<Vec<_>>()
                    .join(", ")
            )));
        }
    }
    if let Some(e) = &o.effort {
        const LEVELS: &[&str] = &["low", "medium", "high", "xhigh", "max"];
        if !LEVELS.contains(&e.as_str()) {
            return Err(Fatal(format!(
                "unknown effort {e:?} — one of: {}",
                LEVELS.join(", ")
            )));
        }
    }
    Ok(o)
}

/// Entry point proper.
pub fn run() -> Result<(), Fatal> {
    let opts = parse(std::env::args().skip(1))?;

    if opts.help {
        print!("{USAGE}");
        return Ok(());
    }
    if opts.version {
        println!("cc7 {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    if opts.demo {
        // Deliberately before any credential check: previewing themes should
        // not require an API key.
        crate::repl::demo(&opts);
        return Ok(());
    }

    let key = Client::resolve_key().map_err(|e| {
        Fatal(match e.hint() {
            Some(h) => format!("{e}\n     {h}"),
            None => e.to_string(),
        })
    })?;
    let client = Client::new(key);

    let catalogue = models::load(&client, opts.refresh_models)
        .map_err(|e| Fatal(format!("could not fetch the model list: {e}")))?;
    if catalogue.is_empty() {
        return Err(Fatal("the API returned no models for this key".into()));
    }

    if opts.list_models {
        let theme = opts
            .theme
            .as_deref()
            .and_then(Theme::by_name)
            .unwrap_or_else(Theme::default_theme);
        print!(
            "{}",
            crate::repl::models_table(&theme, crate::ui::term_size().0, &catalogue, None)
        );
        return Ok(());
    }

    let model = select_model(&catalogue, opts.model.as_deref())?;
    let root = resolve_root(opts.root.as_deref())?;

    crate::repl::start(client, model, catalogue, Sandbox::new(&root), opts)
}

/// Resolve the requested model against the live catalogue.
fn select_model(catalogue: &[ModelInfo], requested: Option<&str>) -> Result<ModelInfo, Fatal> {
    let id = match requested {
        Some(q) => models::resolve(catalogue, q).map_err(Fatal)?,
        None => {
            models::pick_default(catalogue).ok_or_else(|| Fatal("no usable model found".into()))?
        }
    };
    catalogue
        .iter()
        .find(|m| m.id == id)
        .cloned()
        // `CCLIENT7_MODEL` can name a model the catalogue does not list;
        // trust it rather than refusing to start.
        .or_else(|| {
            Some(ModelInfo {
                id: id.clone(),
                display_name: id.clone(),
                max_input_tokens: None,
                max_tokens: None,
                capabilities: serde_json::json!({}),
            })
        })
        .ok_or_else(|| Fatal(format!("model {id:?} is not available")))
}

fn resolve_root(requested: Option<&std::path::Path>) -> Result<PathBuf, Fatal> {
    let raw = match requested {
        Some(p) => p.to_path_buf(),
        None => std::env::current_dir().map_err(|e| Fatal(format!("cannot read cwd: {e}")))?,
    };
    if !raw.is_dir() {
        return Err(Fatal(format!("{} is not a directory", raw.display())));
    }
    raw.canonicalize()
        .map_err(|e| Fatal(format!("cannot resolve {}: {e}", raw.display())))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_args(args: &[&str]) -> Result<Options, String> {
        parse(args.iter().map(|s| s.to_string())).map_err(|Fatal(m)| m)
    }

    #[test]
    fn no_arguments_yields_interactive_defaults() {
        let o = parse_args(&[]).unwrap();
        assert_eq!(o, Options::default());
        assert_eq!(o.policy, Policy::Ask, "asking must be the default");
        assert!(o.prompt.is_none());
    }

    #[test]
    fn long_and_short_flags_are_equivalent() {
        let long = parse_args(&["--model", "opus", "--theme", "ice", "--print", "hi"]).unwrap();
        let short = parse_args(&["-m", "opus", "-t", "ice", "-p", "hi"]).unwrap();
        assert_eq!(long, short);
        assert_eq!(long.model.as_deref(), Some("opus"));
        assert_eq!(long.prompt.as_deref(), Some("hi"));
    }

    #[test]
    fn policy_flags_are_honoured() {
        assert_eq!(parse_args(&["--trust"]).unwrap().policy, Policy::Trust);
        assert_eq!(
            parse_args(&["--read-only"]).unwrap().policy,
            Policy::ReadOnly
        );
    }

    #[test]
    fn a_bare_argument_becomes_the_prompt() {
        let o = parse_args(&["what", "does", "this", "do"]).unwrap();
        assert_eq!(o.prompt.as_deref(), Some("what does this do"));
    }

    #[test]
    fn a_bare_argument_alongside_print_is_an_error() {
        // Otherwise one of the two silently wins.
        assert!(parse_args(&["-p", "a", "b"]).is_err());
    }

    #[test]
    fn a_flag_with_a_missing_value_is_reported() {
        let e = parse_args(&["--model"]).unwrap_err();
        assert!(e.contains("needs a value"), "{e}");
    }

    #[test]
    fn unknown_flags_are_rejected_with_a_pointer_to_help() {
        let e = parse_args(&["--frobnicate"]).unwrap_err();
        assert!(e.contains("frobnicate") && e.contains("--help"), "{e}");
    }

    #[test]
    fn an_unknown_theme_lists_the_real_ones() {
        let e = parse_args(&["--theme", "beige"]).unwrap_err();
        assert!(e.contains("vapor"), "{e}");
    }

    #[test]
    fn an_unknown_effort_lists_the_real_levels() {
        let e = parse_args(&["--effort", "turbo"]).unwrap_err();
        assert!(e.contains("xhigh"), "{e}");
        assert!(parse_args(&["--effort", "max"]).is_ok());
    }

    #[test]
    fn help_and_version_short_circuit() {
        assert!(parse_args(&["-h"]).unwrap().help);
        assert!(parse_args(&["--help"]).unwrap().help);
        assert!(parse_args(&["-V"]).unwrap().version);
    }

    #[test]
    fn a_lone_dash_is_treated_as_a_prompt_word_not_a_flag() {
        assert_eq!(parse_args(&["-"]).unwrap().prompt.as_deref(), Some("-"));
    }

    #[test]
    fn usage_documents_every_flag_the_parser_accepts() {
        for flag in [
            "--print",
            "--model",
            "--effort",
            "--theme",
            "--root",
            "--trust",
            "--read-only",
            "--no-tools",
            "--models",
            "--refresh",
            "--demo",
            "--help",
            "--version",
        ] {
            assert!(USAGE.contains(flag), "usage text is missing {flag}");
        }
    }

    #[test]
    fn model_selection_falls_back_to_the_best_available() {
        let catalogue = vec![
            ModelInfo {
                id: "claude-haiku-4-5".into(),
                display_name: "Haiku".into(),
                max_input_tokens: Some(200_000),
                max_tokens: Some(64_000),
                capabilities: serde_json::json!({}),
            },
            ModelInfo {
                id: "claude-opus-5".into(),
                display_name: "Opus".into(),
                max_input_tokens: Some(1_000_000),
                max_tokens: Some(64_000),
                capabilities: serde_json::json!({}),
            },
        ];
        assert_eq!(select_model(&catalogue, None).unwrap().id, "claude-opus-5");
        assert_eq!(
            select_model(&catalogue, Some("haiku")).unwrap().id,
            "claude-haiku-4-5"
        );
        assert!(select_model(&catalogue, Some("gpt-9")).is_err());
    }

    #[test]
    fn a_missing_root_directory_is_reported() {
        let e = resolve_root(Some(std::path::Path::new("/definitely/not/here"))).unwrap_err();
        assert!(e.0.contains("not a directory"), "{}", e.0);
    }
}
