//! Build-time code generation for response codes (feature `response-build`).
//!
//! Call [`generate_response`] from `build.rs` to walk a directory of YAML files and
//! emit one enum per file implementing [`ResponseCodeTrait`](crate::response::ResponseCodeTrait).
//! See the `example` crate for the full setup.
use quote::{format_ident, quote};
use std::{
    env,
    fs::{File, read_to_string},
    io::{self, Write},
    path::Path,
};
use walkdir::WalkDir;
use yaml_rust2::YamlLoader;

/// Errors raised while generating response codes.
#[derive(thiserror::Error, Debug)]
#[non_exhaustive]
pub enum BuildError {
    /// A YAML document does not follow the expected `name: {code, message}` shape.
    #[error("response file format invalid")]
    Format,

    /// A file name cannot be turned into a valid enum name.
    #[error("response file name invalid")]
    File,

    /// The `OUT_DIR` environment variable is missing or not valid UTF-8.
    #[error(transparent)]
    Env(#[from] env::VarError),

    /// Reading a YAML file or writing the generated file failed.
    #[error(transparent)]
    Io(#[from] io::Error),

    /// Walking the input directory failed.
    #[error(transparent)]
    WalkDir(#[from] walkdir::Error),

    /// A YAML file could not be parsed.
    #[error(transparent)]
    Yaml(#[from] yaml_rust2::ScanError),

    /// The generated code could not be parsed.
    #[error(transparent)]
    Syn(#[from] syn::Error),
}

/// Generate response enums from YAML files.
///
/// Walks `input` (relative to the crate root) and writes one formatted Rust enum per
/// YAML file into `OUT_DIR/output`. Each YAML entry is `name: {code, message}`; the
/// enum is named after the file stem (e.g. `general.yml` → `GeneralResponse`).
///
/// - `import_prefix`: prefix prepended to the `axum_cloud` import, e.g. `crate::` when
///   re-exported by the calling crate.
/// - `output`: generated file name inside `OUT_DIR`, included via `include!`.
///
/// This function should be used in `build.rs`.
/// ```ignore
/// [build-dependencies]
/// axum-cloud = { version = "xx", features = ["response-build"] }
/// ```
///
/// ```no_run
/// use axum_cloud::response_build::generate_response;
///
/// generate_response("", "response", "response.rs").unwrap();
/// ```
pub fn generate_response(import_prefix: &str, input: &str, output: &str) -> Result<(), BuildError> {
    let out_dir = env::var("OUT_DIR")?;
    generate_response_in(Path::new(&out_dir), import_prefix, input, output)
}

/// Implementation of [`generate_response`] with an explicit output directory, kept
/// separate so it can be unit tested without a build script environment.
fn generate_response_in(
    out_dir: &Path,
    import_prefix: &str,
    input: &str,
    output: &str,
) -> Result<(), BuildError> {
    let outfile = out_dir.join(output);
    let mut output = File::create(&outfile)?;
    writeln!(
        output,
        "use {}axum_cloud::response::ResponseCodeTrait;",
        import_prefix
    )?;
    for entry in WalkDir::new(input) {
        let entry = entry?;
        if entry.file_type().is_file() {
            let file = read_to_string(entry.path())?;
            let yaml = YamlLoader::load_from_str(&file)?;
            // An empty file (or one with only comments) produces no documents.
            let doc = yaml.first().ok_or(BuildError::Format)?;
            let mut entries = Vec::new();
            for (name, field) in doc.as_hash().ok_or(BuildError::Format)? {
                entries.push((
                    format_ident!("{}", name.as_str().ok_or(BuildError::Format)?),
                    field["code"].as_i64().ok_or(BuildError::Format)?,
                    field["message"].as_str().ok_or(BuildError::Format)?,
                ));
            }

            let file_stem = entry.path().file_stem().ok_or(BuildError::File)?;
            let stem = file_stem.to_str().ok_or(BuildError::File)?;
            if stem.is_empty()
                || !stem.starts_with(|c: char| c.is_alphabetic() || c == '_')
                || !stem.chars().all(|c| c.is_alphanumeric() || c == '_')
            {
                return Err(BuildError::File);
            }
            let mut chars = stem.chars();
            let s = chars.next().unwrap().to_uppercase().collect::<String>() + chars.as_str();
            let enum_name = format_ident!("{}Response", s);
            let names = entries.iter().map(|(name, _, _)| name);
            let enum_code = entries
                .iter()
                .map(|(name, code, _)| quote! { #enum_name::#name => #code });
            let enum_message = entries
                .iter()
                .map(|(name, _, message)| quote! { #enum_name::#name => #message });
            let content = quote! {
                pub enum #enum_name {
                    #(#names),*
                }

                impl ResponseCodeTrait for #enum_name {
                    fn code(&self) -> i64 {
                        match self {
                            #(#enum_code),*
                        }
                    }

                    fn message(&self) -> &'static str {
                        match self {
                            #(#enum_message),*
                        }
                    }
                }
            };

            write!(
                output,
                "{}",
                prettyplease::unparse(&syn::parse_file(&content.to_string())?)
            )?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{
        fs::{create_dir_all, remove_dir_all},
        path::PathBuf,
        process,
        sync::atomic::{AtomicUsize, Ordering},
    };

    use super::*;

    /// Unique temporary directory, created on demand.
    fn temp_dir() -> PathBuf {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let dir = env::temp_dir().join(format!(
            "axum-cloud-response-build-{}-{}",
            process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        create_dir_all(&dir).unwrap();
        dir
    }

    /// Write fixture files into a temporary directory and return its path.
    fn fixture(files: &[(&str, &str)]) -> String {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let dir = temp_dir().join(format!(
            "fixture-{}",
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        create_dir_all(&dir).unwrap();
        for (name, content) in files {
            std::fs::write(dir.join(name), content).unwrap();
        }
        dir.display().to_string()
    }

    #[test]
    fn generates_enums_from_yaml_files() {
        let out_dir = temp_dir();
        let fixture = fixture(&[(
            "general.yml",
            "Ok:\n  code: 0\n  message: ok\nNotFound:\n  code: 404\n  message: not_found\n",
        )]);
        generate_response_in(&out_dir, "crate::", &fixture, "response.rs").unwrap();
        remove_dir_all(&fixture).unwrap();

        let generated = read_to_string(out_dir.join("response.rs")).unwrap();
        remove_dir_all(&out_dir).unwrap();

        assert!(generated.contains("use crate::axum_cloud::response::ResponseCodeTrait;"));
        assert!(generated.contains("pub enum GeneralResponse"));
        assert!(generated.contains("GeneralResponse::Ok => 0"));
        assert!(generated.contains("GeneralResponse::NotFound => 404"));
        assert!(generated.contains(r#"GeneralResponse::Ok => "ok""#));
        assert!(generated.contains(r#"GeneralResponse::NotFound => "not_found""#));
    }

    #[test]
    fn rejects_invalid_yaml_shape() {
        let out_dir = temp_dir();
        let fixture = fixture(&[("bad.yml", "- this is a list, not a mapping\n")]);
        let err = generate_response_in(&out_dir, "", &fixture, "out.rs").unwrap_err();
        remove_dir_all(&fixture).unwrap();
        remove_dir_all(&out_dir).unwrap();

        assert!(matches!(err, BuildError::Format));
    }

    #[test]
    fn rejects_empty_yaml_files() {
        let out_dir = temp_dir();
        let fixture = fixture(&[("empty.yml", "")]);
        let err = generate_response_in(&out_dir, "", &fixture, "out.rs").unwrap_err();
        remove_dir_all(&fixture).unwrap();
        remove_dir_all(&out_dir).unwrap();

        // An empty file must be a format error, not a panic.
        assert!(matches!(err, BuildError::Format));
    }

    #[test]
    fn rejects_invalid_file_stem() {
        let out_dir = temp_dir();
        let fixture = fixture(&[("bad-name.yml", "Ok:\n  code: 0\n  message: ok\n")]);
        let err = generate_response_in(&out_dir, "", &fixture, "out.rs").unwrap_err();
        remove_dir_all(&fixture).unwrap();
        remove_dir_all(&out_dir).unwrap();

        assert!(matches!(err, BuildError::File));
    }
}
