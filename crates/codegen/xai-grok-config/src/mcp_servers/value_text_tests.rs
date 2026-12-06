use super::*;

const CORPUS: &[&str] = &[
    "",
    "plain",
    "p@ss$word",
    "pa${ss",
    "$$x",
    "$${X}",
    "${A:-${B}}",
    "$1",
    "$é",
    "${}",
    "${:-x}",
    "a$",
    "$ 5",
    "$@",
    "${A}${B}",
    "Bearer $TOKEN",
    "Bearer  $TOKEN",
    "${HOME}/a and ${OTHER}",
    "${A.B:-text}",
    "a${X:-}",
    "${UNCLOSED $NAME",
];

/// The pieces are read the way `shellexpand` reads a value, so a bump of it that reads `$`
/// differently fails here before any classification goes wrong.
#[test]
fn the_names_a_value_references_are_the_names_shellexpand_looks_up() {
    for value in CORPUS {
        let mut looked_up = Vec::new();
        let _ = shellexpand::env_with_context(value, |name: &str| {
            looked_up.push(name.to_owned());
            Ok::<Option<&str>, ()>(None)
        });
        let named: Vec<String> = pieces(value)
            .filter_map(|(_, piece)| match piece {
                Piece::Var { name, .. } => Some(name.to_owned()),
                Piece::Text | Piece::Dollar | Piece::Unclosed => None,
            })
            .collect();
        assert_eq!(looked_up, named, "{value:?}");
        let rebuilt: String = pieces(value).map(|(raw, _)| raw).collect();
        assert_eq!(*value, rebuilt);
    }
}

#[test]
fn literal_value_is_one_pass_with_nothing_set() {
    for (value, literal) in [
        ("a$$b", "a$b"),
        ("pa${ss", "pa${ss"),
        ("p@ss$word", "p@ss$word"),
        ("$${X}", "${X}"),
        ("a${X:-}", "a"),
        ("${A:-${B}}", "${B}"),
        ("a$", "a$"),
    ] {
        assert_eq!(literal, literal_value(value), "{value:?}");
    }
}

#[test]
fn each_value_has_one_class() {
    const REF: &str = "secret:mcp.gh.env.TOKEN.3f9a1c07";
    let env_ref = |variable| ValueClass::EnvRef { variable };
    let fallback = |variable| ValueClass::EnvFallback { variable };
    for (value, class) in [
        ("", ValueClass::Empty),
        (
            REF,
            ValueClass::SecretRef(SecretRef::parse(REF).expect("a ref")),
        ),
        ("${TOKEN}", env_ref("TOKEN")),
        ("$TOKEN", env_ref("TOKEN")),
        ("${TOKEN:-}", env_ref("TOKEN")),
        ("${A}${B}", env_ref("A")),
        ("Bearer $T", env_ref("T")),
        ("bearer $T", env_ref("T")),
        ("Token ${X}", env_ref("X")),
        ("DPoP ${X}", env_ref("X")),
        ("${TOKEN:-sk-live}", fallback("TOKEN")),
        ("Bearer ${TOKEN:-sk-live}", fallback("TOKEN")),
        ("${HOME}/${TOKEN:-sk-live}", fallback("HOME")),
        ("${A.B:-sk-live}", fallback("A.B")),
        ("Bearer  $T", ValueClass::Literal),
        ("Splunk ${X}", ValueClass::Literal),
        ("Bearer", ValueClass::Literal),
        ("Bearer ", ValueClass::Literal),
        ("${HOME}/a", ValueClass::Literal),
        ("p@ss$word", ValueClass::Literal),
        ("pa${ss", ValueClass::Literal),
        ("a$$b", ValueClass::Literal),
        ("$1", ValueClass::Literal),
        ("${A.B}", ValueClass::Literal),
        ("${}", ValueClass::Literal),
        ("${:-sk-live}", ValueClass::Literal),
        ("$$${TOKEN}", ValueClass::Literal),
        ("costs $ 5", ValueClass::Literal),
        ("sk-live", ValueClass::Literal),
    ] {
        assert_eq!(class, ValueClass::of(value), "{value:?}");
    }
}

#[test]
fn a_variable_counts_only_when_it_changes_what_the_server_gets() {
    const SET: &str = "MLX_AGENT_TEST_VALUE_TEXT_SET";
    const EMPTY: &str = "MLX_AGENT_TEST_VALUE_TEXT_EMPTY";
    const UNSET: &str = "MLX_AGENT_TEST_VALUE_TEXT_UNSET";
    // SAFETY: no other test reads or writes these variables.
    unsafe {
        std::env::set_var(SET, "1");
        std::env::set_var(EMPTY, "");
        std::env::remove_var(UNSET);
    }

    assert_eq!(Some(SET.to_owned()), variable_set_here(&format!("p${SET}")));
    assert_eq!(
        Some(SET.to_owned()),
        variable_set_here(&format!("${UNSET}/${{{SET}}}"))
    );
    assert_eq!(
        Some(EMPTY.to_owned()),
        variable_set_here(&format!("a${EMPTY}"))
    );
    assert_eq!(None, variable_set_here(&format!("a${{{EMPTY}:-}}")));
    assert_eq!(
        Some(SET.to_owned()),
        variable_set_here(&format!("a${{{EMPTY}:-}}p${SET}"))
    );
    assert_eq!(None, variable_set_here(&format!("p${UNSET}")));
    assert_eq!(None, variable_set_here(&format!("p$${SET}")));
    assert_eq!(None, variable_set_here("no variables"));
}
