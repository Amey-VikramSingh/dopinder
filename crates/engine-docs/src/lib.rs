//! # engine-docs
//!
//! Turns data into documents. Today: PDFs made with [Typst](https://typst.app),
//! a modern typesetting tool that handles Devanagari and maths well.
//!
//! How a render works:
//!
//! ```text
//!   template (.typ, written by us)  ─┐
//!   data (JSON, e.g. from a model)  ─┼─▶ temp folder ─▶ `typst compile` ─▶ PDF
//!   inputs (small strings, e.g. mode)┘
//! ```
//!
//! The template reads the data with `json("data.json")`. Model output is
//! therefore only ever *data* that the template displays as text; it is never
//! pasted into the template as Typst code, so nothing a model writes can run
//! as code inside the renderer.
//!
//! We call the `typst` program rather than linking Typst as a library: it
//! keeps our build small and simple, and the program is one download
//! (`winget install Typst.Typst`). The renderer finds it through the
//! `TYPST_PATH` environment variable, on the PATH, or in winget's install
//! folder (see [`find_typst`]).

use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    time::Duration,
};

use serde_json::Value;
use thiserror::Error;
use tokio::process::Command;
use tracing::debug;

/// Something went wrong while making a document.
#[derive(Debug, Error)]
pub enum DocError {
    /// The `typst` program couldn't be started.
    #[error(
        "can't run Typst ({0}). Install it with: winget install Typst.Typst \
         (then open a new terminal), or set TYPST_PATH to typst.exe"
    )]
    NotInstalled(String),
    /// Typst ran but reported an error (usually a template mistake).
    #[error("Typst could not make the PDF:\n{0}")]
    Failed(String),
    #[error("timed out after {0} seconds")]
    Timeout(u64),
    #[error("file problem: {0}")]
    Io(#[from] std::io::Error),
}

/// Renders Typst templates to PDF by running the `typst` program.
#[derive(Debug, Clone)]
pub struct TypstRenderer {
    program: PathBuf,
    /// Extra folders with fonts (system fonts are always available).
    font_paths: Vec<PathBuf>,
    timeout: Duration,
}

impl Default for TypstRenderer {
    fn default() -> Self {
        Self {
            // If nothing is found, keep the bare name: running it then fails
            // with a "not found" error that includes install instructions.
            program: find_typst().unwrap_or_else(|| PathBuf::from("typst")),
            font_paths: Vec::new(),
            timeout: Duration::from_secs(60),
        }
    }
}

impl TypstRenderer {
    /// Use a specific `typst` program instead of the default lookup.
    pub fn with_program(mut self, program: impl Into<PathBuf>) -> Self {
        self.program = program.into();
        self
    }

    /// Also look for fonts in this folder (e.g. bundled Noto fonts on a server).
    pub fn with_font_path(mut self, folder: impl Into<PathBuf>) -> Self {
        self.font_paths.push(folder.into());
        self
    }

    /// Typst's version line, e.g. `typst 0.15.1 (9dfd3a08)`. A cheap way to
    /// check it is installed before doing real work.
    pub async fn version(&self) -> Result<String, DocError> {
        let output = Command::new(&self.program)
            .arg("--version")
            .output()
            .await
            .map_err(|err| DocError::NotInstalled(err.to_string()))?;
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    }

    /// Render `template` with `data` into a PDF at `output`.
    ///
    /// `inputs` become `sys.inputs` inside the template, for small switches
    /// like `("mode", "answers")`.
    pub async fn render_pdf(
        &self,
        template: &str,
        data: &Value,
        inputs: &[(&str, &str)],
        output: &Path,
    ) -> Result<(), DocError> {
        // Each render gets its own temp folder, deleted automatically when
        // `job` goes out of scope. Typst may only read files inside it
        // (`--root`), so a template can't reach anything else on the disk.
        let job = tempfile::tempdir()?;
        let main = job.path().join("main.typ");
        std::fs::write(&main, template)?;
        std::fs::write(
            job.path().join("data.json"),
            serde_json::to_vec_pretty(data).map_err(std::io::Error::other)?,
        )?;
        if let Some(parent) = output.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }

        let args = compile_args(job.path(), &main, output, inputs, &self.font_paths);
        debug!(program = %self.program.display(), ?args, "running typst");
        let run = Command::new(&self.program)
            .args(&args)
            .kill_on_drop(true) // if we time out, don't leave typst running
            .output();
        let result = tokio::time::timeout(self.timeout, run)
            .await
            .map_err(|_| DocError::Timeout(self.timeout.as_secs()))?
            .map_err(|err| DocError::NotInstalled(err.to_string()))?;

        if !result.status.success() {
            return Err(DocError::Failed(
                String::from_utf8_lossy(&result.stderr).trim().to_string(),
            ));
        }
        Ok(())
    }
}

/// Where is `typst`? In order:
/// 1. the `TYPST_PATH` environment variable,
/// 2. any folder on the PATH,
/// 3. winget's package folder.
///
/// Step 3 matters because winget updates the PATH only for terminals opened
/// *after* the install: without it, Typst would look "not installed" in
/// every terminal that was already open.
pub fn find_typst() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("TYPST_PATH").filter(|path| !path.is_empty()) {
        return Some(PathBuf::from(path));
    }
    let exe = if cfg!(windows) { "typst.exe" } else { "typst" };
    if let Some(found) = std::env::var_os("PATH")
        .iter()
        .flat_map(std::env::split_paths)
        .map(|folder| folder.join(exe))
        .find(|candidate| candidate.is_file())
    {
        return Some(found);
    }
    let local = std::env::var_os("LOCALAPPDATA")?;
    find_in_winget_packages(
        &Path::new(&local)
            .join("Microsoft")
            .join("WinGet")
            .join("Packages"),
    )
}

/// winget unpacks Typst to
/// `Packages\Typst.Typst_<source id>\typst-<platform>\typst.exe`.
fn find_in_winget_packages(packages: &Path) -> Option<PathBuf> {
    let subfolders = |folder: &Path, prefix: &str| -> Vec<PathBuf> {
        let Ok(entries) = std::fs::read_dir(folder) else {
            return Vec::new();
        };
        entries
            .flatten()
            .filter(|entry| entry.file_name().to_string_lossy().starts_with(prefix))
            .map(|entry| entry.path())
            .collect()
    };
    subfolders(packages, "Typst.Typst_")
        .iter()
        .flat_map(|package| subfolders(package, "typst-"))
        .map(|folder| folder.join("typst.exe"))
        .find(|candidate| candidate.is_file())
}

/// The command line for one compile, kept separate so it can be tested.
fn compile_args(
    root: &Path,
    main: &Path,
    output: &Path,
    inputs: &[(&str, &str)],
    font_paths: &[PathBuf],
) -> Vec<OsString> {
    let mut args: Vec<OsString> = vec!["compile".into(), "--root".into(), root.into()];
    for (key, value) in inputs {
        args.push("--input".into());
        args.push(format!("{key}={value}").into());
    }
    for folder in font_paths {
        args.push("--font-path".into());
        args.push(folder.into());
    }
    args.push(main.into());
    args.push(output.into());
    args
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn builds_the_compile_command() {
        let args = compile_args(
            Path::new("job"),
            Path::new("job/main.typ"),
            Path::new("out.pdf"),
            &[("mode", "answers")],
            &[PathBuf::from("fonts")],
        );
        let args: Vec<String> = args
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            args,
            [
                "compile",
                "--root",
                "job",
                "--input",
                "mode=answers",
                "--font-path",
                "fonts",
                "job/main.typ",
                "out.pdf"
            ]
        );
    }

    #[test]
    fn finds_typst_in_a_winget_style_folder() {
        let packages = tempfile::tempdir().unwrap();
        let folder = packages
            .path()
            .join("Typst.Typst_Microsoft.Winget.Source_8wekyb3d8bbwe")
            .join("typst-x86_64-pc-windows-msvc");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("typst.exe"), b"").unwrap();
        // An unrelated package must be ignored.
        std::fs::create_dir_all(packages.path().join("Other.App_1")).unwrap();

        let found = find_in_winget_packages(packages.path()).unwrap();
        assert_eq!(found, folder.join("typst.exe"));
        assert_eq!(
            find_in_winget_packages(&packages.path().join("missing")),
            None
        );
    }

    #[tokio::test]
    async fn missing_program_gives_install_instructions() {
        let renderer = TypstRenderer::default().with_program("definitely-not-typst-xyz");
        let err = renderer.version().await.unwrap_err();
        assert!(err.to_string().contains("winget install Typst.Typst"));
    }

    /// Needs Typst installed; skipped (with a note) when it isn't, so the
    /// test suite still runs on machines without it.
    #[tokio::test]
    async fn renders_devanagari_data_to_a_pdf() {
        let renderer = TypstRenderer::default();
        if renderer.version().await.is_err() {
            eprintln!("skipping: typst is not installed");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let output = dir.path().join("test.pdf");
        let template = r#"
            #let data = json("data.json")
            #set text(font: ("Nirmala UI", "Noto Sans Devanagari"))
            = #data.title
            #sys.inputs.at("mode", default: "none")
        "#;
        renderer
            .render_pdf(
                template,
                &json!({"title": "संधि अभ्यास"}),
                &[("mode", "dpp")],
                &output,
            )
            .await
            .unwrap();
        let bytes = std::fs::read(&output).unwrap();
        assert!(bytes.starts_with(b"%PDF"), "output is a PDF");
    }

    #[tokio::test]
    async fn template_mistakes_are_reported() {
        let renderer = TypstRenderer::default();
        if renderer.version().await.is_err() {
            eprintln!("skipping: typst is not installed");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let err = renderer
            .render_pdf(
                "#this-function-does-not-exist()",
                &json!({}),
                &[],
                &dir.path().join("x.pdf"),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, DocError::Failed(_)), "got {err:?}");
    }
}
