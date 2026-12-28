//! HELDA: grammars syntect's default set lacks (.env, TOML, INI, Dockerfile,
//! ignore files), written here as flat rules: each is a regex with the scopes
//! of its captures, tried at every position of a line, first one wins.
//! `$` here is the end of the text, not of the line: a line ends in `\n`.

use syntect::parsing::{
    Scope, SyntaxSetBuilder,
    syntax_definition::{Context, ContextReference, MatchOperation, MatchPattern, Pattern, SyntaxDefinition},
};

/// A regex, the scope of all it matches ("" for none), and the scopes of its groups.
type Rule = (&'static str, &'static str, &'static [(usize, &'static str)]);

const DOUBLE: Rule = (r#""(?:[^"\\\n]|\\.)*"?"#, "string.quoted.double", &[]);
const SINGLE: Rule = (r"'[^'\n]*'?", "string.quoted.single", &[]);
const VARIABLE: Rule = (r"\$\{[^}\n]*\}|\$[A-Za-z_]\w*", "variable.other", &[]);

const ENV: &[Rule] = &[
    (r"^\s*#.*", "comment.line", &[]),
    (r"\s#.*", "comment.line", &[]),
    (r"^\s*(?:(export)\s+)?([A-Za-z_][\w.-]*)\s*(=)", "", &[(1, "keyword.other"), (2, "entity.name.function"), (3, "keyword.operator")]),
    DOUBLE,
    SINGLE,
    VARIABLE,
    (r"(?i)(?<==)(?:true|false|yes|no|on|off)(?=\s*(?:#|$))", "constant.language.boolean", &[]),
    (r"(?<==)-?\d+(?:\.\d+)?(?=\s*(?:#|$))", "constant.numeric", &[]),
    (r"(?<==)[^\s#$]+", "string.unquoted", &[]),
];

const TOML: &[Rule] = &[
    (r"#.*", "comment.line", &[]),
    (r"^\s*(\[\[?)([^\]\n]*)(\]\]?)", "", &[(1, "punctuation.definition"), (2, "entity.name.type"), (3, "punctuation.definition")]),
    DOUBLE,
    SINGLE,
    (r"([A-Za-z0-9_.-]+)\s*(=)", "", &[(1, "entity.name.function"), (2, "keyword.operator")]),
    (r"\b(?:true|false)\b", "constant.language.boolean", &[]),
    (r"\b\d{4}-\d{2}-\d{2}(?:[Tt ]\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:[Zz]|[+-]\d{2}:\d{2})?)?", "constant.numeric", &[]),
    (r"[+-]?\b(?:0x[0-9A-Fa-f_]+|0o[0-7_]+|0b[01_]+|\d[\d_]*(?:\.\d[\d_]*)?(?:[eE][+-]?\d+)?)\b", "constant.numeric", &[]),
];

const INI: &[Rule] = &[
    (r"^\s*[;#].*", "comment.line", &[]),
    (r"^\s*(\[)([^\]\n]*)(\])", "", &[(1, "punctuation.definition"), (2, "entity.name.type"), (3, "punctuation.definition")]),
    (r"^\s*([^=:\s\[][^=:\n]*?)\s*([=:])", "", &[(1, "entity.name.function"), (2, "keyword.operator")]),
    DOUBLE,
    SINGLE,
    (r"(?i)\b(?:true|false|yes|no|on|off)\b(?=\s*$)", "constant.language.boolean", &[]),
    (r"(?<=[=:\s])-?\d+(?:\.\d+)?(?=\s*$)", "constant.numeric", &[]),
];

const IGNORE: &[Rule] = &[
    (r"^\s*#.*", "comment.line", &[]),
    (r"^!", "keyword.operator", &[]),
    (r"\*\*|\*|\?|\[[^\]\n]*\]", "constant.other", &[]),
    (r"/", "punctuation.separator", &[]),
];

const DOCKERFILE: &[Rule] = &[
    (r"^\s*#.*", "comment.line", &[]),
    (r"^\s*(?i:FROM|RUN|CMD|LABEL|MAINTAINER|EXPOSE|ENV|ADD|COPY|ENTRYPOINT|VOLUME|USER|WORKDIR|ARG|ONBUILD|STOPSIGNAL|HEALTHCHECK|SHELL)\b", "keyword.other", &[]),
    (r"\bAS\b", "keyword.other", &[]),
    DOUBLE,
    SINGLE,
    VARIABLE,
    (r"(?<=\s)--[a-z][a-z0-9-]*", "entity.name.function", &[]),
    (r"&&|\|\||\\(?=\s*$)", "keyword.operator", &[]),
];

/// The grammars: a name, the names an editor asks for them by, a scope, the rules.
const GRAMMARS: &[(&str, &[&str], &str, &[Rule])] = &[
    ("DotENV", &["env"], "source.env", ENV),
    ("TOML", &["toml"], "source.toml", TOML),
    ("INI", &["ini", "cfg", "conf", "properties"], "source.ini", INI),
    ("Ignore", &["gitignore"], "source.ignore", IGNORE),
    ("Dockerfile", &["dockerfile"], "source.dockerfile", DOCKERFILE),
];

/// syntect lets a grammar file name a context, not code: read one the way a file would.
fn named(context: &str) -> ContextReference {
    serde_json::from_value(serde_json::json!({ "Named": context })).expect("a context reference")
}

fn scope(name: &str) -> Scope {
    Scope::new(name).expect("a valid scope")
}

fn definition(name: &str, extensions: &[&str], top: &str, rules: &[Rule]) -> SyntaxDefinition {
    let top = scope(top);
    let mut main = Context::new(true);
    main.meta_content_scope = vec![top];
    main.patterns = rules
        .iter()
        .map(|(regex, whole, groups)| {
            let whole = if whole.is_empty() { Vec::new() } else { vec![scope(whole)] };
            let groups = (!groups.is_empty()).then(|| groups.iter().map(|(group, name)| (*group, vec![scope(name)])).collect());
            Pattern::Match(MatchPattern::new(false, (*regex).to_owned(), whole, groups, MatchOperation::None, None))
        })
        .collect();
    // What syntect's own loader adds to every grammar: where parsing starts.
    let mut start = Context::new(false);
    start.meta_content_scope = vec![top];
    start.patterns = vec![Pattern::Match(MatchPattern::new(false, String::new(), Vec::new(), None, MatchOperation::Push(vec![named("__main")]), None))];
    let mut outer = Context::new(true);
    outer.patterns = vec![Pattern::Include(named("main"))];
    SyntaxDefinition {
        name: name.to_owned(),
        file_extensions: extensions.iter().map(|e| (*e).to_owned()).collect(),
        scope: top,
        first_line_match: None,
        hidden: false,
        variables: Default::default(),
        contexts: [("main", main), ("__start", start), ("__main", outer)].into_iter().map(|(name, context)| (name.to_owned(), context)).collect(),
    }
}

pub(crate) fn add_to(builder: &mut SyntaxSetBuilder) {
    for (name, extensions, top, rules) in GRAMMARS {
        builder.add(definition(name, extensions, top, rules));
    }
}
