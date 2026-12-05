use super::*;

const TOKEN: &str = "ghp_sentinel0123456789abcdef";
const OPAQUE: &str = "opaque-sentinel-77d1";

fn stdio(args: &[&str]) -> acp::McpServer {
    acp::McpServer::Stdio(
        acp::McpServerStdio::new("srv", "npx").args(args.iter().map(|a| (*a).to_owned()).collect()),
    )
}

fn http(url: &str) -> acp::McpServer {
    acp::McpServer::Http(acp::McpServerHttp::new("srv", url))
}

fn assert_hidden(scan: &TargetScan) {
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
    let scan = scan_target(&stdio(&[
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
    let scan = scan_target(&stdio(&["--token", "--verbose", "--key="]));
    assert_eq!(
        TargetScan {
            target: "npx --token --verbose --key=".to_owned(),
            warnings: Vec::new(),
        },
        scan
    );
}

#[test]
fn url_secrets_are_named_and_replaced() {
    let scan = scan_target(&http(&format!(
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
    let scan = scan_target(&stdio(&[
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
        let scan = scan_target(&server);
        assert!(scan.warnings.is_empty(), "{:?}", scan.warnings);
        assert_eq!(shown, scan.target);
    }
}
