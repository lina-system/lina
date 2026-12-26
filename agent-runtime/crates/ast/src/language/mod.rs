//! Vendored and extended language definitions for ast-grep integration.
//!
//! Originally derived from `ast-grep-language` v0.39.9, stripped of
//! serde/ignore machinery, and extended with additional languages. Grammars
//! are either linked in or downloaded as WebAssembly; see [`grammar`].

pub mod grammar;
mod parsers;
pub mod wasm_grammars;

use std::{borrow::Cow, fmt, path::Path, sync::LazyLock};

use ast_grep_core::{
	AstGrep, Doc, Language, Node,
	matcher::{KindMatcher, Pattern, PatternBuilder, PatternError},
	meta_var::MetaVariable,
	tree_sitter::{LanguageExt, StrDoc, TSLanguage, TSRange},
};

use self::grammar::{GrammarSource, LanguageGrammar, WasmGrammar};

/// Grammar source of a language: `native <parsers fn>` or `wasm <wasm_grammars
/// static>`.
macro_rules! grammar {
	(native $func:ident) => {
		GrammarSource::Native(parsers::$func)
	};
	(wasm $grammar:ident) => {
		GrammarSource::Wasm(&wasm_grammars::$grammar)
	};
}

/// Parses `src` into a [`StrDoc`]. ast-grep's own `StrDoc::try_new` uses a
/// bare parser, which cannot run wasm grammars.
fn parse_doc<L: LanguageExt + LanguageGrammar>(src: &str, lang: L) -> Result<StrDoc<L>, String> {
	let language = lang.grammar().load().map_err(|err| err.to_string())?;
	let tree = grammar::parse(&language, src, None)
		.map_err(|err| err.to_string())?
		.ok_or("tree-sitter produced no tree")?;
	Ok(StrDoc { src: src.to_owned(), lang, tree })
}

fn ast_grep_doc<L: LanguageExt + LanguageGrammar>(src: &str, lang: L) -> AstGrep<StrDoc<L>> {
	AstGrep::doc(parse_doc(src, lang).unwrap_or_else(|err| panic!("{err}")))
}

fn loaded_language(lang: &impl LanguageGrammar) -> TSLanguage {
	lang.grammar().load().unwrap_or_else(|err| panic!("{err}"))
}

fn pre_process_pattern(expando: char, query: &str) -> Cow<'_, str> {
	let mut ret = Vec::with_capacity(query.len());
	let mut dollar_count = 0;
	for c in query.chars() {
		if c == '$' {
			dollar_count += 1;
			continue;
		}
		let need_replace = matches!(c, 'A'..='Z' | '_') || dollar_count == 3;
		let sigil = if need_replace { expando } else { '$' };
		ret.extend(std::iter::repeat_n(sigil, dollar_count));
		dollar_count = 0;
		ret.push(c);
	}
	let sigil = if dollar_count == 3 { expando } else { '$' };
	ret.extend(std::iter::repeat_n(sigil, dollar_count));
	Cow::Owned(ret.into_iter().collect())
}

macro_rules! impl_lang_struct {
	($lang:ident, custom, $($grammar:tt)+) => {};
	($lang:ident, stub, $($grammar:tt)+) => {
		impl_lang_struct!(@emit $lang, (), $($grammar)+);
	};
	($lang:ident, $char:expr, $($grammar:tt)+) => {
		impl_lang_struct!(@emit $lang, (
			fn expando_char(&self) -> char { $char }
			fn pre_process_pattern<'q>(&self, query: &'q str) -> Cow<'q, str> {
				pre_process_pattern(self.expando_char(), query)
			}
		), $($grammar)+);
	};
	(@emit $lang:ident, ($($extra:tt)*), $($grammar:tt)+) => {
		#[derive(Clone, Copy, Debug)]
		pub struct $lang;
		impl LanguageGrammar for $lang {
			fn grammar(&self) -> GrammarSource {
				grammar!($($grammar)+)
			}
		}
		impl Language for $lang {
			fn kind_to_id(&self, kind: &str) -> u16 {
				self.get_ts_language().id_for_node_kind(kind, true)
			}
			fn field_to_id(&self, field: &str) -> Option<u16> {
				self.get_ts_language().field_id_for_name(field).map(|f| f.get())
			}
			$($extra)*
			fn build_pattern(&self, builder: &PatternBuilder) -> Result<Pattern, PatternError> {
				builder.build(|src| parse_doc(src, *self))
			}
		}
		impl LanguageExt for $lang {
			fn ast_grep<S: AsRef<str>>(&self, source: S) -> AstGrep<StrDoc<Self>> {
				ast_grep_doc(source.as_ref(), *self)
			}
			fn get_ts_language(&self) -> TSLanguage {
				loaded_language(self)
			}
		}
	};
}

/// Declares every supported language struct, `SupportLang`, alias lookup,
/// extension mapping, and trait dispatch from one table.
macro_rules! define_langs {
	($( $lang:ident => {
		name: $name:expr,
		ext: [$($ext:expr),* $(,)?],
		aliases: [$($alias:expr),* $(,)?],
		expando: $expando:tt,
		grammar: $($grammar:tt)+
	} ),* $(,)?) => {
		$( impl_lang_struct!($lang, $expando, $($grammar)+); )*

		/// All supported languages for ast-grep structural search/replace.
		#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
		pub enum SupportLang { $( $lang, )* }

		static SORTED_ALIASES: LazyLock<Box<[&'static str]>> = LazyLock::new(|| {
			let mut aliases = vec![ $( $( $alias, )* )* ];
			aliases.sort_unstable();
			aliases.into_boxed_slice()
		});

		impl SupportLang {
			pub const fn all_langs() -> &'static [Self] {
				&[ $( Self::$lang, )* ]
			}

			/// The canonical lowercase name used as a stable key in alias maps,
			/// file-type inference results, and error messages.
			pub const fn canonical_name(self) -> &'static str {
				match self { $( Self::$lang => $name, )* }
			}

			pub fn from_alias(value: &str) -> Option<Self> {
				let lowered = value.trim().to_ascii_lowercase();
				match lowered.as_str() {
					$( $( $alias => Some(Self::$lang), )* )*
					_ => None,
				}
			}

			pub fn from_path(path: &Path) -> Option<Self> {
				from_extension(path)
			}

			/// Whether a file whose name maps to `self` parses as `explicit` too.
			pub fn parses_as(self, explicit: Self) -> bool {
				use SupportLang::{C, Cpp, JavaScript, ObjC, Tsx, TypeScript};
				self == explicit
					|| matches!(
						(self, explicit),
						(C, Cpp | ObjC) | (JavaScript, TypeScript | Tsx) | (TypeScript, Tsx)
					)
			}

			pub fn sorted_aliases() -> &'static [&'static str] {
				&SORTED_ALIASES
			}

			/// The WebAssembly grammar this language downloads on demand; `None`
			/// when its grammar is linked into the addon.
			pub fn wasm_grammar(self) -> Option<&'static WasmGrammar> {
				match self.grammar() {
					GrammarSource::Wasm(grammar) => Some(grammar),
					GrammarSource::Native(_) => None,
				}
			}
		}

		macro_rules! execute_lang_method {
			($me:expr, $method:ident) => {
				match *$me {
					$( SupportLang::$lang => $lang.$method(), )*
				}
			};
			($me:expr, $method:ident, $arg:expr) => {
				match *$me {
					$( SupportLang::$lang => $lang.$method($arg), )*
				}
			};
		}

		const fn extensions(lang: SupportLang) -> &'static [&'static str] {
			match lang {
				$( SupportLang::$lang => &[ $($ext),* ], )*
			}
		}
	};
}

define_langs! {
	Astro      => { name: "astro",      ext: ["astro"],                                                                 aliases: ["astro"],                                              expando: stub,   grammar: wasm ASTRO },
	Bash       => { name: "bash",       ext: ["bash","bats","cgi","command","env","fcgi","ksh","sh","tmux","tool","zsh"], aliases: ["bash","sh","zsh","ksh","bats"],                     expando: stub,   grammar: native language_bash },
	C          => { name: "c",          ext: ["c","h"],                                                                 aliases: ["c","h"],                                              expando: '𐀀',    grammar: native language_c },
	Cmake      => { name: "cmake",      ext: ["cmake"],                                                                 aliases: ["cmake"],                                              expando: 'µ',    grammar: wasm CMAKE },
	Cpp        => { name: "cpp",        ext: ["cc","hpp","cpp","c++","hh","cxx","cu","cuh","ino"],                      aliases: ["cpp","c++","cc","cxx","hh","hpp","cu","cuh","ino"], expando: '𐀀',    grammar: native language_cpp },
	CSharp     => { name: "csharp",     ext: ["cs"],                                                                    aliases: ["csharp","c#","cs"],                                   expando: 'µ',    grammar: wasm CSHARP },
	Dart       => { name: "dart",       ext: ["dart"],                                                                  aliases: ["dart"],                                               expando: stub,   grammar: wasm DART },
	Clojure    => { name: "clojure",    ext: ["clj","cljs","cljc","edn"],                                               aliases: ["clj","cljc","cljs","clojure","clojurescript","edn"], expando: stub,   grammar: wasm CLOJURE },
	Css        => { name: "css",        ext: ["css","scss"],                                                            aliases: ["css"],                                                expando: '_',    grammar: native language_css },
	Diff       => { name: "diff",       ext: ["diff","patch"],                                                          aliases: ["diff","patch"],                                       expando: stub,   grammar: native language_diff },
	Dockerfile => { name: "dockerfile", ext: ["dockerfile"],                                                            aliases: ["docker","dockerfile","containerfile"],                expando: 'µ',    grammar: wasm DOCKERFILE },
	EmacsLisp  => { name: "emacs-lisp", ext: ["el"],                                                                    aliases: ["emacs-lisp","emacslisp","elisp","el"],                expando: stub,   grammar: wasm EMACS_LISP },
	Elixir     => { name: "elixir",     ext: ["ex","exs"],                                                              aliases: ["elixir","ex","exs"],                                  expando: 'µ',    grammar: wasm ELIXIR },
	Erlang     => { name: "erlang",     ext: ["erl","hrl"],                                                             aliases: ["erlang","erl","hrl"],                                 expando: 'µ',    grammar: wasm ERLANG },
	Fortran    => { name: "fortran",    ext: ["f90","f95","f03","f08"],                                                 aliases: ["fortran","f90","f95","f03","f08"],                    expando: '𐀀',    grammar: wasm FORTRAN },
	Go         => { name: "go",         ext: ["go"],                                                                    aliases: ["go","golang"],                                        expando: 'µ',    grammar: native language_go },
	Graphql    => { name: "graphql",    ext: ["graphql","gql"],                                                         aliases: ["graphql","gql"],                                      expando: stub,   grammar: wasm GRAPHQL },
	Haskell    => { name: "haskell",    ext: ["hs"],                                                                    aliases: ["haskell","hs"],                                       expando: 'µ',    grammar: wasm HASKELL },
	Hcl        => { name: "hcl",        ext: ["hcl","tf","tfvars"],                                                     aliases: ["hcl","tf","tfvars","terraform"],                      expando: 'µ',    grammar: wasm HCL },
	Html       => { name: "html",       ext: ["html","htm","xhtml"],                                                    aliases: ["html","htm","xhtml"],                                 expando: custom, grammar: native language_html },
	Ini        => { name: "ini",        ext: ["ini","cfg","conf","properties"],                                         aliases: ["ini","cfg","conf","config","properties"],             expando: 'µ',    grammar: wasm INI },
	Java       => { name: "java",       ext: ["java"],                                                                  aliases: ["java"],                                               expando: stub,   grammar: native language_java },
	JavaScript => { name: "javascript", ext: ["cjs","js","mjs","jsx"],                                                  aliases: ["javascript","js","jsx","mjs","cjs"],                  expando: stub,   grammar: native language_javascript },
	Json       => { name: "json",       ext: ["json"],                                                                  aliases: ["json"],                                               expando: stub,   grammar: native language_json },
	Just       => { name: "just",       ext: [],                                                                        aliases: ["just","justfile"],                                    expando: 'µ',    grammar: wasm JUST },
	Julia      => { name: "julia",      ext: ["jl"],                                                                    aliases: ["julia","jl"],                                         expando: 'µ',    grammar: wasm JULIA },
	Kotlin     => { name: "kotlin",     ext: ["kt","ktm","kts"],                                                        aliases: ["kotlin","kt","kts","ktm"],                            expando: 'µ',    grammar: wasm KOTLIN },
	Lua        => { name: "lua",        ext: ["lua"],                                                                   aliases: ["lua"],                                                expando: stub,   grammar: wasm LUA },
	Make       => { name: "make",       ext: ["mk","mak"],                                                              aliases: ["make","makefile","gnumake","mk","mak"],               expando: 'µ',    grammar: wasm MAKE },
	Markdown   => { name: "markdown",   ext: ["md","markdown","mdx"],                                                   aliases: ["markdown","md","mdx"],                                expando: stub,   grammar: native language_markdown },
	Nix        => { name: "nix",        ext: ["nix"],                                                                   aliases: ["nix"],                                                expando: '_',    grammar: wasm NIX },
	ObjC       => { name: "objc",       ext: ["m"],                                                                     aliases: ["objc","obj-c","objective-c","m","mm"],                expando: '𐀀',    grammar: wasm OBJC },
	Ocaml      => { name: "ocaml",      ext: ["ml"],                                                                    aliases: ["ocaml","ml"],                                         expando: 'µ',    grammar: wasm OCAML },
	Odin       => { name: "odin",       ext: ["odin"],                                                                  aliases: ["odin"],                                               expando: 'µ',    grammar: wasm ODIN },
	Php        => { name: "php",        ext: ["php"],                                                                   aliases: ["php"],                                                expando: 'µ',    grammar: wasm PHP },
	Powershell => { name: "powershell", ext: ["ps1","psm1"],                                                            aliases: ["powershell","ps1","psm1"],                            expando: 'µ',    grammar: wasm POWERSHELL },
	Proto      => { name: "protobuf",   ext: ["proto"],                                                                 aliases: ["protobuf","proto"],                                   expando: 'µ',    grammar: wasm PROTOBUF },
	Python     => { name: "python",     ext: ["py","py3","pyi"],                                                        aliases: ["python","py","py3","pyi"],                            expando: 'µ',    grammar: native language_python },
	R          => { name: "r",          ext: ["r"],                                                                     aliases: ["r"],                                                  expando: 'µ',    grammar: wasm R },
	Regex      => { name: "regex",      ext: [],                                                                        aliases: ["regex","re"],                                         expando: stub,   grammar: native language_regex },
	Ruby       => { name: "ruby",       ext: ["rb","rbw","gemspec"],                                                    aliases: ["ruby","rb","rbw","gemspec"],                          expando: 'µ',    grammar: wasm RUBY },
	Rust       => { name: "rust",       ext: ["rs"],                                                                    aliases: ["rust","rs"],                                          expando: 'µ',    grammar: native language_rust },
	Scala      => { name: "scala",      ext: ["scala","sc","sbt"],                                                      aliases: ["scala","sc","sbt"],                                   expando: stub,   grammar: wasm SCALA },
	Solidity   => { name: "solidity",   ext: ["sol"],                                                                   aliases: ["solidity","sol"],                                     expando: stub,   grammar: wasm SOLIDITY },
	Sql        => { name: "sql",        ext: ["sql"],                                                                   aliases: ["sql"],                                                expando: 'µ',    grammar: wasm SQL },
	Starlark   => { name: "starlark",   ext: ["star","bzl"],                                                            aliases: ["starlark","star","bzl","bazel","skylark"],            expando: 'µ',    grammar: wasm STARLARK },
	Svelte     => { name: "svelte",     ext: ["svelte"],                                                                aliases: ["svelte"],                                             expando: stub,   grammar: wasm SVELTE },
	Swift      => { name: "swift",      ext: ["swift"],                                                                 aliases: ["swift"],                                              expando: 'µ',    grammar: wasm SWIFT },
	Toml       => { name: "toml",       ext: ["toml"],                                                                  aliases: ["toml"],                                               expando: stub,   grammar: native language_toml },
	Tlaplus    => { name: "tlaplus",    ext: ["tla"],                                                                   aliases: ["tla","tla+","tlaplus","pluscal","pcal"],              expando: 'µ',    grammar: wasm TLAPLUS },
	Tsx        => { name: "tsx",        ext: ["tsx"],                                                                   aliases: ["tsx"],                                                expando: stub,   grammar: native language_tsx },
	TypeScript => { name: "typescript", ext: ["ts","cts","mts"],                                                        aliases: ["typescript","ts","mts","cts"],                        expando: stub,   grammar: native language_typescript },
	Verilog    => { name: "verilog",    ext: ["v","sv","svh","vh"],                                                     aliases: ["verilog","systemverilog","sv","svh","vh","v"],        expando: 'µ',    grammar: wasm VERILOG },
	Vue        => { name: "vue",        ext: ["vue"],                                                                   aliases: ["vue"],                                                expando: stub,   grammar: wasm VUE },
	Xml        => { name: "xml",        ext: ["xml","xsl","xslt","svg","plist"],                                        aliases: ["xml","xsl","xslt","svg","plist"],                     expando: stub,   grammar: wasm XML },
	Yaml       => { name: "yaml",       ext: ["yaml","yml"],                                                            aliases: ["yaml","yml"],                                         expando: stub,   grammar: native language_yaml },
	Zig        => { name: "zig",        ext: ["zig"],                                                                   aliases: ["zig"],                                                expando: 'µ',    grammar: wasm ZIG },
}

// ── Html (custom implementation with injection support) ──────────────────

#[derive(Clone, Copy, Debug)]
pub struct Html;

impl LanguageGrammar for Html {
	fn grammar(&self) -> GrammarSource {
		grammar!(native language_html)
	}
}

impl Language for Html {
	fn expando_char(&self) -> char {
		'z'
	}

	fn pre_process_pattern<'q>(&self, query: &'q str) -> Cow<'q, str> {
		pre_process_pattern(self.expando_char(), query)
	}

	fn kind_to_id(&self, kind: &str) -> u16 {
		self.get_ts_language().id_for_node_kind(kind, true)
	}

	fn field_to_id(&self, field: &str) -> Option<u16> {
		self
			.get_ts_language()
			.field_id_for_name(field)
			.map(|f| f.get())
	}

	fn build_pattern(&self, builder: &PatternBuilder) -> Result<Pattern, PatternError> {
		builder.build(|src| parse_doc(src, *self))
	}
}

impl LanguageExt for Html {
	fn ast_grep<S: AsRef<str>>(&self, source: S) -> AstGrep<StrDoc<Self>> {
		ast_grep_doc(source.as_ref(), *self)
	}

	fn get_ts_language(&self) -> TSLanguage {
		loaded_language(self)
	}

	fn injectable_languages(&self) -> Option<&'static [&'static str]> {
		Some(&["css", "js", "ts", "tsx", "scss", "less", "stylus", "coffee"])
	}

	fn extract_injections<L: LanguageExt>(
		&self,
		root: Node<StrDoc<L>>,
	) -> Vec<(String, Vec<TSRange>)> {
		let lang = root.lang();
		let mut injections = Vec::new();
		for (elem, default_lang) in [("script_element", "js"), ("style_element", "css")] {
			for node in root.find_all(KindMatcher::new(elem, lang.clone())) {
				let injected = find_html_lang(&node).unwrap_or_else(|| default_lang.into());
				if let Some(content) = node.children().find(|c| c.kind() == "raw_text") {
					injections.push((injected, vec![node_to_range(&content)]));
				}
			}
		}
		injections
	}
}

fn find_html_lang<D: Doc>(node: &Node<D>) -> Option<String> {
	let html = node.lang();
	let attr_matcher = KindMatcher::new("attribute", html.clone());
	let name_matcher = KindMatcher::new("attribute_name", html.clone());
	let val_matcher = KindMatcher::new("attribute_value", html.clone());
	node.find_all(attr_matcher).find_map(|attr| {
		let name = attr.find(&name_matcher)?;
		if name.text() != "lang" {
			return None;
		}
		Some(attr.find(&val_matcher)?.text().to_string())
	})
}

fn node_to_range<D: Doc>(node: &Node<D>) -> TSRange {
	let r = node.range();
	let sp = node.start_pos().byte_point();
	let ep = node.end_pos().byte_point();
	TSRange {
		start_byte:  r.start,
		end_byte:    r.end,
		start_point: tree_sitter::Point::new(sp.0, sp.1),
		end_point:   tree_sitter::Point::new(ep.0, ep.1),
	}
}

impl fmt::Display for SupportLang {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		write!(f, "{self:?}")
	}
}

/// A rule file's `language:` field: any alias [`SupportLang::from_alias`]
/// accepts.
impl<'de> serde::Deserialize<'de> for SupportLang {
	fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
		let alias = <Cow<'de, str>>::deserialize(deserializer)?;
		Self::from_alias(&alias)
			.ok_or_else(|| serde::de::Error::custom(format!("unsupported language `{alias}`")))
	}
}

macro_rules! impl_lang_method {
	($method:ident, ($($pname:tt: $ptype:ty),*) => $return_type:ty) => {
		#[inline]
		fn $method(&self, $($pname: $ptype),*) -> $return_type {
			execute_lang_method! { self, $method $(, $pname)* }
		}
	};
}

impl Language for SupportLang {
	impl_lang_method!(kind_to_id, (kind: &str) => u16);

	impl_lang_method!(field_to_id, (field: &str) => Option<u16>);

	impl_lang_method!(meta_var_char, () => char);

	impl_lang_method!(expando_char, () => char);

	impl_lang_method!(extract_meta_var, (source: &str) => Option<MetaVariable>);

	impl_lang_method!(build_pattern, (builder: &PatternBuilder) => Result<Pattern, PatternError>);

	fn pre_process_pattern<'q>(&self, query: &'q str) -> Cow<'q, str> {
		execute_lang_method! { self, pre_process_pattern, query }
	}

	fn from_path<P: AsRef<Path>>(path: P) -> Option<Self> {
		from_extension(path.as_ref())
	}
}

impl LanguageGrammar for SupportLang {
	impl_lang_method!(grammar, () => GrammarSource);
}

impl LanguageExt for SupportLang {
	impl_lang_method!(get_ts_language, () => TSLanguage);

	impl_lang_method!(injectable_languages, () => Option<&'static [&'static str]>);

	fn ast_grep<S: AsRef<str>>(&self, source: S) -> AstGrep<StrDoc<Self>> {
		ast_grep_doc(source.as_ref(), *self)
	}

	fn extract_injections<L: LanguageExt>(
		&self,
		root: Node<StrDoc<L>>,
	) -> Vec<(String, Vec<TSRange>)> {
		match self {
			Self::Html => Html.extract_injections(root),
			_ => Vec::new(),
		}
	}
}

/// Guess language from file extension.
fn from_extension(path: &Path) -> Option<SupportLang> {
	let name = path.file_name()?.to_str()?;
	match name {
		"Makefile" | "makefile" | "GNUmakefile" => return Some(SupportLang::Make),
		"Justfile" | "justfile" => return Some(SupportLang::Just),
		"CMakeLists.txt" => return Some(SupportLang::Cmake),
		".emacs" => return Some(SupportLang::EmacsLisp),
		"Dockerfile" | "dockerfile" | "Containerfile" | "containerfile" => {
			return Some(SupportLang::Dockerfile);
		},
		_ if name.starts_with("Dockerfile.") || name.starts_with("dockerfile.") => {
			return Some(SupportLang::Dockerfile);
		},
		_ => {},
	}

	// Extensionless shell rc/profile files. `Path::extension` returns `None`
	// for both bare (`zshrc`) and dotfile (`.zshrc`) forms.
	let stem = name.strip_prefix('.').unwrap_or(name);
	if matches!(
		stem,
		"zshrc"
			| "zshenv"
			| "zprofile"
			| "zlogin"
			| "zlogout"
			| "zsh_aliases"
			| "bashrc"
			| "bash_profile"
			| "bash_login"
			| "bash_logout"
			| "bash_aliases"
			| "profile"
			| "kshrc"
			| "mkshrc"
			| "shrc"
	) {
		return Some(SupportLang::Bash);
	}

	let ext = path.extension()?.to_str()?;
	// GCC's convention: an uppercase `.C`/`.H` is C++, not C.
	if ext == "C" || ext == "H" {
		return Some(SupportLang::Cpp);
	}
	SupportLang::all_langs().iter().copied().find(|&l| {
		extensions(l)
			.iter()
			.any(|known| known.eq_ignore_ascii_case(ext))
	})
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn infers_cuda_sources_and_headers_as_cpp() {
		assert_eq!(SupportLang::from_path(Path::new("kernel.cu")), Some(SupportLang::Cpp));
		assert_eq!(SupportLang::from_path(Path::new("kernel.cuh")), Some(SupportLang::Cpp));
	}

	#[test]
	fn infers_languages_from_extensions_in_any_case() {
		assert_eq!(SupportLang::from_path(Path::new("analysis.R")), Some(SupportLang::R));
		assert_eq!(SupportLang::from_path(Path::new("solver.F90")), Some(SupportLang::Fortran));
		assert_eq!(SupportLang::from_path(Path::new("MAIN.PY")), Some(SupportLang::Python));
		assert_eq!(SupportLang::from_path(Path::new("kernel.C")), Some(SupportLang::Cpp));
		assert_eq!(SupportLang::from_path(Path::new("kernel.c")), Some(SupportLang::C));
	}

	#[test]
	fn resolves_cuda_language_aliases_as_cpp() {
		assert_eq!(SupportLang::from_alias("cu"), Some(SupportLang::Cpp));
		assert_eq!(SupportLang::from_alias("cuh"), Some(SupportLang::Cpp));
	}
}
