use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use crate::domain::model::ParsedFile;
pub use crate::domain::projection::ViewProvider;
use crate::error::Result;
use crate::language::Language;
use crate::parser::{self, LanguageParser, builtin_parser};
use crate::resolver::{ImportResolver, rust};
use crate::scanner::{self, ScannedFile};

pub(crate) struct ParsedSources {
    pub(crate) files: Vec<ParsedFile>,
    pub(crate) rust_symbols: HashMap<String, rust::RustResolutionSymbols>,
}

/// Extensions supplied by the caller for a single analysis pipeline.
#[derive(Default)]
pub struct AnalysisPlugins<'a> {
    parsers: BTreeMap<Language, &'a dyn LanguageParser>,
    sources: BTreeMap<String, SourceOverride<'a>>,
    resolvers: BTreeMap<Language, &'a dyn ImportResolver>,
    source_resolvers: BTreeMap<String, &'a dyn ImportResolver>,
    views: Vec<&'a dyn ViewProvider>,
}

struct SourceOverride<'a> {
    language: Language,
    parser: Option<&'a dyn LanguageParser>,
}

impl<'a> AnalysisPlugins<'a> {
    /// Use `parser` for files detected as `language` in this pipeline.
    pub fn register_parser(&mut self, language: Language, parser: &'a dyn LanguageParser) {
        self.parsers.insert(language, parser);
    }

    /// Detect an additional extension as `language`. A leading dot is optional.
    ///
    /// Registration replaces any previous binding for this extension and takes precedence
    /// over the built-in mapping. The language also controls filtering and default resolution.
    pub fn register_extension(&mut self, extension: &str, language: Language) {
        self.sources.insert(
            extension_key(extension),
            SourceOverride {
                language,
                parser: None,
            },
        );
    }

    /// Scan and parse this extension using a dedicated parser and a stable report language.
    ///
    /// The parser applies only to this extension, before any per-language registration.
    pub fn register_source(
        &mut self,
        extension: &str,
        language: Language,
        parser: &'a dyn LanguageParser,
    ) {
        self.sources.insert(
            extension_key(extension),
            SourceOverride {
                language,
                parser: Some(parser),
            },
        );
    }

    /// Use this resolver for a report language's imports and re-exports.
    pub fn register_resolver(&mut self, language: Language, resolver: &'a dyn ImportResolver) {
        self.resolvers.insert(language, resolver);
    }

    /// Use a dedicated resolver for files with this extension, before any language override.
    pub fn register_source_resolver(&mut self, extension: &str, resolver: &'a dyn ImportResolver) {
        self.source_resolvers
            .insert(extension_key(extension), resolver);
    }

    /// Register a complete parser and resolver for a supported language and its extensions.
    ///
    /// Named extensions replace their previous individual parser and resolver overrides.
    pub fn register_language(
        &mut self,
        language: Language,
        extensions: &[&str],
        parser: &'a dyn LanguageParser,
        resolver: &'a dyn ImportResolver,
    ) {
        self.register_parser(language, parser);
        self.register_resolver(language, resolver);
        for extension in extensions {
            self.register_extension(extension, language);
            self.source_resolvers.remove(&extension_key(extension));
        }
    }

    /// Append a view provider. Built-in views keep their IDs and order.
    ///
    /// A custom view must use a nonempty ID outside built-in names and the
    /// `folders-d` namespace. The first custom view with an ID wins.
    pub fn register_view(&mut self, provider: &'a dyn ViewProvider) {
        self.views.push(provider);
    }

    pub(crate) fn views(&self) -> &[&dyn ViewProvider] {
        &self.views
    }

    pub(crate) fn resolver(&self, file: &ParsedFile) -> Option<&dyn ImportResolver> {
        source_extension(Path::new(&file.path))
            .and_then(|extension| self.source_resolvers.get(&extension).copied())
            .or_else(|| self.resolvers.get(&file.language).copied())
    }

    pub(crate) fn language_for_extension(&self, extension: &str) -> Option<Language> {
        let extension = extension.to_ascii_lowercase();
        self.sources
            .get(&extension)
            .map(|source| source.language)
            .or_else(|| Language::from_normalized_extension(&extension))
    }

    pub(crate) fn parse_files(
        &self,
        scanned: Vec<ScannedFile>,
        include_tests: bool,
    ) -> Result<ParsedSources> {
        let mut files = Vec::with_capacity(scanned.len());
        let mut rust_symbols = HashMap::new();
        if self.parsers.is_empty() && self.sources.is_empty() {
            scanner::process_sources(
                &scanned,
                |file, source| parse_builtin(file, source, include_tests),
                |_, (parsed, symbols)| {
                    if let Some(symbols) = symbols {
                        rust_symbols.insert(parsed.path.clone(), symbols);
                    }
                    files.push(parsed);
                },
            )?;
        } else {
            // Caller-supplied parsers can keep thread-local state and need not be Sync.
            for file in scanned {
                let mut parsed = parser::parse_file_with(
                    &file.abs_path,
                    &file.rel_path,
                    self.parser(file.language, &file.abs_path),
                    include_tests,
                )?;
                // Source identity comes from discovery. Parsers supply the file's syntax facts.
                parsed.path = file.rel_path;
                parsed.language = file.language;
                files.push(parsed);
            }
        }
        Ok(ParsedSources {
            files,
            rust_symbols,
        })
    }

    fn parser(&self, language: Language, path: &Path) -> &dyn LanguageParser {
        let source_parser = source_extension(path)
            .and_then(|extension| self.sources.get(&extension))
            .and_then(|source| source.parser);
        source_parser
            .or_else(|| self.parsers.get(&language).copied())
            .unwrap_or_else(|| builtin_parser(language))
    }
}

fn parse_builtin(
    file: &ScannedFile,
    source: &str,
    include_tests: bool,
) -> Result<(ParsedFile, Option<rust::RustResolutionSymbols>)> {
    let path = &file.rel_path;
    if file.language == Language::Rust {
        // Extract both sets of facts from the same source snapshot. Drop the
        // tree here so workers never queue whole syntax trees.
        let (parsed, tree) =
            parser::rust::RustParser::parse_with_tree(path, source, include_tests)?;
        let symbols = rust::symbols_from_tree(tree.as_ref(), path, source, &parsed.raw_imports);
        Ok((parsed, Some(symbols)))
    } else {
        Ok((
            parser::parse_source(path, source, file.language, include_tests)?,
            None,
        ))
    }
}

fn extension_key(extension: &str) -> String {
    extension.trim_start_matches('.').to_ascii_lowercase()
}

fn source_extension(path: &Path) -> Option<String> {
    path.extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
}
