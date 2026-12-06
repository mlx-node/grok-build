use super::*;

const TOKEN: &str = "ghp_sentinel0123456789abcdef";
const OPAQUE: &str = "opaque-sentinel-77d1";

fn stdio(args: &[&str]) -> WrittenTarget {
    WrittenTarget::Command {
        command: "npx".to_owned(),
        args: args.iter().map(|a| (*a).to_owned()).collect(),
    }
}

fn http(url: &str) -> WrittenTarget {
    WrittenTarget::Url(url.to_owned())
}

/// What the doctor prints for a server named `srv`: its target line and its warnings.
#[derive(Debug, PartialEq, Eq)]
struct Scanned {
    target: String,
    warnings: Vec<String>,
}

fn scan(target: &WrittenTarget) -> Scanned {
    let scan = scan_target(target);
    Scanned {
        target: super::super::target_line(&scan.shown),
        warnings: scan
            .findings
            .iter()
            .map(|finding| finding.warning("srv"))
            .collect(),
    }
}

fn assert_hidden(scan: &Scanned) {
    let shown = format!("{} {}", scan.target, scan.warnings.join(" "));
    assert!(
        !shown.contains(TOKEN) && !shown.contains(OPAQUE),
        "a secret was shown: {shown}"
    );
}

#[test]
fn secret_names_are_words_not_substrings() {
    for name in [
        "--token",
        "--api-key",
        "API_KEY",
        "key",
        "--client-secret",
        "access_token",
        "Authorization",
        "x-api-key",
        "apiKey",
        "--password",
        "sig",
    ] {
        assert!(is_secret_name(name), "{name}");
    }
    for name in [
        "--author",
        "--sort-key",
        "monkey",
        "--port",
        "keyboard",
        "--tokens-max",
    ] {
        assert!(!is_secret_name(name), "{name}");
    }
}

#[test]
fn secret_args_are_named_by_position_and_never_shown() {
    let scan = scan(&stdio(&[
        "-y",
        "mcp-remote",
        &format!("--api-key={OPAQUE}"),
        "--token",
        OPAQUE,
        TOKEN,
        "--header",
        &format!("Authorization: Bearer {OPAQUE}"),
        "--port",
        "8080",
    ]));

    assert_hidden(&scan);
    assert_eq!(
        "npx -y mcp-remote --api-key=<redacted> --token <redacted> <redacted> --header \
         Authorization: <redacted> --port 8080",
        scan.target
    );
    let positions: Vec<&str> = scan
        .warnings
        .iter()
        .map(|warning| warning.split(" looks").next().unwrap_or_default())
        .collect();
    assert_eq!(
        vec![
            "argument 3 (--api-key=…)",
            "argument 5 (the value of --token)",
            "argument 6 (starts like an access token)",
            "argument 8 (header `Authorization`)",
        ],
        positions
    );
}

#[test]
fn a_flag_followed_by_another_flag_has_no_value_to_warn_about() {
    let scan = scan(&stdio(&["--token", "--verbose", "--key="]));
    assert_eq!(
        Scanned {
            target: "npx --token --verbose --key=".to_owned(),
            warnings: Vec::new(),
        },
        scan
    );
}

#[test]
fn url_secrets_are_named_and_replaced() {
    let scan = scan(&http(&format!(
        "https://user:{OPAQUE}@mcp.example.test/v1/{TOKEN}/sse?team=grok&api_key={OPAQUE}&q={TOKEN}"
    )));

    assert_hidden(&scan);
    assert_eq!(
        "https://user:REDACTED@mcp.example.test/v1/REDACTED/sse?team=grok&api_key=REDACTED&q=REDACTED",
        scan.target
    );
    assert_eq!(
        vec![
            "password".to_owned(),
            "path".to_owned(),
            "query parameter `api_key`".to_owned(),
            "query parameter `q`".to_owned(),
        ],
        scan.warnings
            .iter()
            .map(|warning| {
                warning
                    .trim_start_matches("the URL ")
                    .split(" looks")
                    .next()
                    .unwrap_or_default()
                    .to_owned()
            })
            .collect::<Vec<_>>()
    );
}

#[test]
fn a_url_arg_is_scanned_like_a_url() {
    let scan = scan(&stdio(&[
        "mcp-remote",
        &format!("https://mcp.example.test/sse?token={OPAQUE}"),
    ]));
    assert_hidden(&scan);
    assert_eq!(
        "npx mcp-remote https://mcp.example.test/sse?token=REDACTED",
        scan.target
    );
    assert_eq!(1, scan.warnings.len(), "{:?}", scan.warnings);
    assert!(
        scan.warnings
            .iter()
            .all(|w| w.starts_with("argument 2 (URL query parameter `token`)")),
        "{:?}",
        scan.warnings
    );
}

#[test]
fn a_clean_target_is_shown_as_it_is() {
    for (server, shown) in [
        (
            stdio(&[
                "-y",
                "@modelcontextprotocol/server-github",
                "--port",
                "8080",
            ]),
            "npx -y @modelcontextprotocol/server-github --port 8080",
        ),
        (
            http("https://mcp.example.test/mcp?team=grok"),
            "https://mcp.example.test/mcp?team=grok",
        ),
    ] {
        let scan = scan(&server);
        assert!(scan.warnings.is_empty(), "{:?}", scan.warnings);
        assert_eq!(shown, scan.target);
    }
}

#[test]
fn a_whole_ref_or_env_ref_is_never_a_finding() {
    for server in [
        stdio(&["--token", "secret:mcp.srv.arg.2.0a1b2c3d"]),
        stdio(&["server-postgres", "secret:mcp.srv.arg.2.0a1b2c3d"]),
        stdio(&["${DB_URL}", "Authorization: ${AUTH}", "${TOKEN:-}"]),
        stdio(&["--token", "${T}"]),
        stdio(&["--api-key=${API_KEY}"]),
        http("https://mcp.example.test/mcp?api_key=secret:mcp.srv.query.api_key.0a1b2c3d"),
        http("https://mcp.example.test/mcp?token=${TOKEN}"),
        http("https://user:${PASSWORD}@mcp.example.test/mcp"),
    ] {
        let scan = scan(&server);
        assert!(scan.warnings.is_empty(), "{server:?}: {:?}", scan.warnings);
    }
}

#[test]
fn findings_name_the_place_a_selection_can_move() {
    let places = |target: WrittenTarget| -> Vec<TargetPlace> {
        scan_target(&target)
            .findings
            .into_iter()
            .map(|finding| finding.place)
            .collect()
    };

    assert_eq!(
        vec![TargetPlace::Arg(2), TargetPlace::Arg(3)],
        places(stdio(&["--token", OPAQUE, TOKEN]))
    );
    assert_eq!(
        vec![
            TargetPlace::Password,
            TargetPlace::Path,
            TargetPlace::Query("api_key".to_owned()),
        ],
        places(http(&format!(
            "https://u:{OPAQUE}@h.test/v1/{TOKEN}?api_key={OPAQUE}&team=grok"
        )))
    );
    assert_eq!(
        vec![TargetPlace::Text],
        places(http(&format!("mcp.example.test/{TOKEN}")))
    );
}

#[test]
fn a_query_value_is_replaced_and_every_other_byte_kept() {
    let scan = scan(&http(&format!(
        "https://h.test/mcp?team=a%20b&token={OPAQUE}&flag#frag"
    )));

    assert_eq!(
        "https://h.test/mcp?team=a%20b&token=REDACTED&flag#frag",
        scan.target
    );
    assert!(
        scan.warnings[0].contains("--query srv:token"),
        "{:?}",
        scan.warnings
    );
}
