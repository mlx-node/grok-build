use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use xai_acp_lib::acp;
use xai_grok_config::mcp_servers::{
    RefPlace, SecretBinding, SecretOrigin, SecretRef, http_secret_dest, stdio_secret_dest,
};
use xai_grok_secrets::StoredValue;
use zeroize::Zeroizing;

use super::{NEEDS_SECRET, StoreRead, apply, plan};
use crate::servers::McpError;

const SENTINEL: &str = "sk-sentinel-7f3a91c2";
const TOKEN_REF: &str = "secret:mcp.github.env.GITHUB_TOKEN.3f9a1c07";
const KEY_REF: &str = "secret:mcp.linear.header.X-Api-Key.a1b2c3d4";
const URL: &str = "https://mcp.linear.example/mcp";

fn stdio(env: &[(&str, &str)], args: &[&str]) -> acp::McpServer {
    acp::McpServer::Stdio(
        acp::McpServerStdio::new("github", "npx")
            .args(args.iter().map(|a| (*a).to_owned()).collect())
            .env(
                env.iter()
                    .map(|&(name, value)| acp::EnvVariable::new(name, value))
                    .collect(),
            ),
    )
}

fn http(url: &str, headers: &[(&str, &str)]) -> acp::McpServer {
    acp::McpServer::Http(
        acp::McpServerHttp::new("linear", url).headers(
            headers
                .iter()
                .map(|&(name, value)| acp::HttpHeader::new(name, value))
                .collect(),
        ),
    )
}

fn binding(origin: SecretOrigin, keys: &[&str]) -> SecretBinding {
    SecretBinding {
        origin,
        ref_places: keys
            .iter()
            .map(|k| RefPlace::Value((*k).to_owned()))
            .collect::<BTreeSet<_>>(),
    }
}

fn stdio_dest(args: &[&str]) -> String {
    stdio_secret_dest(
        Path::new("npx"),
        &args.iter().map(|a| (*a).to_owned()).collect::<Vec<_>>(),
    )
}

fn stored(id_ref: &str, server: &str, origin: &str, dest: &str) -> StoreRead {
    let id = SecretRef::parse(id_ref).expect("ref").id();
    StoreRead {
        values: BTreeMap::from([(
            id,
            StoredValue {
                value: Zeroizing::new(SENTINEL.to_owned()),
                origin: origin.to_owned(),
                server: server.to_owned(),
                dest: dest.to_owned(),
                created_at: 1,
            },
        )]),
        reset: false,
    }
}

fn env_of(server: &acp::McpServer) -> Vec<(String, String)> {
    let acp::McpServer::Stdio(stdio) = server else {
        panic!("stdio");
    };
    stdio
        .env
        .iter()
        .map(|v| (v.name.clone(), v.value.clone()))
        .collect()
}

fn headers_of(server: &acp::McpServer) -> Vec<(String, String)> {
    let acp::McpServer::Http(http) = server else {
        panic!("http");
    };
    http.headers
        .iter()
        .map(|h| (h.name.clone(), h.value.clone()))
        .collect()
}

/// The status of a refused server, after checking that nothing the caller could print or log
/// carries the value.
fn refused(result: Result<acp::McpServer, McpError>) -> &'static str {
    let error = match result {
        Ok(server) => panic!("expected a refusal, got {:?}", env_or_headers(&server)),
        Err(error) => error,
    };
    for text in [error.to_string(), format!("{error:?}")] {
        assert!(!text.contains(SENTINEL), "{text}");
    }
    error
        .credential_failure()
        .expect("a credential failure")
        .status
}

fn env_or_headers(server: &acp::McpServer) -> Vec<(String, String)> {
    match server {
        acp::McpServer::Stdio(_) => env_of(server),
        _ => headers_of(server),
    }
}

fn resolve(
    server: acp::McpServer,
    binding: &SecretBinding,
    store: &StoreRead,
) -> Result<acp::McpServer, McpError> {
    let plan = plan(&server, Some(binding))?.expect("a ref to resolve");
    apply(server, &plan, store).map(|(server, _)| server)
}

#[test]
fn a_server_without_refs_needs_no_binding_and_no_store() {
    for server in [
        stdio(&[("MODE", "read")], &[]),
        http(URL, &[("X-Team", "grok")]),
        stdio(&[("T", &format!("Bearer {TOKEN_REF}"))], &[]),
    ] {
        assert!(matches!(plan(&server, None), Ok(None)), "{server:?}");
    }
}

#[test]
fn a_user_toml_env_ref_resolves_and_leaves_other_values_alone() {
    let args = ["-y", "@github/mcp"];
    let server = stdio(
        &[
            ("GITHUB_TOKEN", TOKEN_REF),
            ("MODE", "read"),
            // Came from `${VAR}`: not a ref key, so it stays the literal text.
            ("FROM_VAR", "secret:mcp.github.env.FROM_VAR.00000000"),
        ],
        &args,
    );
    let store = stored(TOKEN_REF, "github", "user", &stdio_dest(&args));

    let resolved = resolve(
        server,
        &binding(SecretOrigin::UserToml, &["GITHUB_TOKEN"]),
        &store,
    )
    .expect("resolves");

    assert_eq!(
        vec![
            ("GITHUB_TOKEN".to_owned(), SENTINEL.to_owned()),
            ("MODE".to_owned(), "read".to_owned()),
            (
                "FROM_VAR".to_owned(),
                "secret:mcp.github.env.FROM_VAR.00000000".to_owned()
            ),
        ],
        env_of(&resolved)
    );
}

/// The stderr log scrubs exactly the values that came from refs.
#[test]
fn the_values_resolved_from_refs_come_back_beside_the_server() {
    let args = ["-y", "@github/mcp"];
    let server = stdio(&[("GITHUB_TOKEN", TOKEN_REF), ("MODE", "read")], &args);
    let store = stored(TOKEN_REF, "github", "user", &stdio_dest(&args));
    let binding = binding(SecretOrigin::UserToml, &["GITHUB_TOKEN"]);
    let plan = plan(&server, Some(&binding))
        .expect("plans")
        .expect("a ref to resolve");

    let (_, values) = apply(server, &plan, &store).expect("resolves");

    let values: Vec<&str> = values.iter().map(|value| value.as_str()).collect();
    assert_eq!(vec![SENTINEL], values);
}

#[test]
fn project_and_plugin_header_refs_resolve_for_their_own_origin() {
    let dest = http_secret_dest(URL).expect("dest");
    let root = PathBuf::from("/work/repo");
    for (origin, key) in [
        (
            SecretOrigin::ProjectToml { root: root.clone() },
            "project:/work/repo",
        ),
        (
            SecretOrigin::Plugin {
                id: "user/0a1b2c3d/linear".to_owned(),
                root: PathBuf::from("/plugins/linear"),
            },
            "plugin:user/0a1b2c3d/linear",
        ),
    ] {
        let resolved = resolve(
            // Header names match the ref in any case.
            http(URL, &[("x-api-key", KEY_REF)]),
            &binding(origin, &["x-api-key"]),
            &stored(KEY_REF, "linear", key, &dest),
        )
        .expect("resolves");
        assert_eq!(
            vec![("x-api-key".to_owned(), SENTINEL.to_owned())],
            headers_of(&resolved)
        );
    }
}

#[test]
fn a_ref_that_only_came_from_var_expansion_stays_literal() {
    let server = stdio(&[("GITHUB_TOKEN", TOKEN_REF)], &[]);

    assert!(matches!(
        plan(&server, Some(&binding(SecretOrigin::UserToml, &[]))),
        Ok(None)
    ));
}

#[test]
fn a_definition_the_agent_did_not_load_never_resolves() {
    let server = stdio(&[("GITHUB_TOKEN", TOKEN_REF)], &[]);

    assert_eq!(NEEDS_SECRET, refused(plan(&server, None).map(|_| server)));
}

#[test]
fn other_tools_files_and_clients_may_not_use_stored_values() {
    for origin in [
        SecretOrigin::McpJson,
        SecretOrigin::ClaudeJson,
        SecretOrigin::Cursor,
        SecretOrigin::Client,
    ] {
        let server = stdio(&[("GITHUB_TOKEN", TOKEN_REF)], &[]);
        let result = plan(&server, Some(&binding(origin.clone(), &["GITHUB_TOKEN"])));
        assert_eq!(NEEDS_SECRET, refused(result.map(|_| server)), "{origin:?}");
    }
}

#[test]
fn a_value_stored_for_another_origin_is_refused() {
    let args = ["-y", "@github/mcp"];
    for stored_origin in ["project:/work/repo", "plugin:user/0a1b2c3d/github", "users"] {
        let result = resolve(
            stdio(&[("GITHUB_TOKEN", TOKEN_REF)], &args),
            &binding(SecretOrigin::UserToml, &["GITHUB_TOKEN"]),
            &stored(TOKEN_REF, "github", stored_origin, &stdio_dest(&args)),
        );
        assert_eq!(NEEDS_SECRET, refused(result), "{stored_origin}");
    }
    let result = resolve(
        stdio(&[("GITHUB_TOKEN", TOKEN_REF)], &args),
        &binding(
            SecretOrigin::ProjectToml {
                root: PathBuf::from("/clone/of/repo"),
            },
            &["GITHUB_TOKEN"],
        ),
        &stored(
            TOKEN_REF,
            "github",
            "project:/work/repo",
            &stdio_dest(&args),
        ),
    );
    assert_eq!(NEEDS_SECRET, refused(result), "a cloned project");
}

#[test]
fn a_value_stored_for_another_destination_is_refused() {
    let args = ["-y", "@github/mcp"];
    let user = binding(SecretOrigin::UserToml, &["GITHUB_TOKEN"]);
    let store = stored(TOKEN_REF, "github", "user", &stdio_dest(&args));
    for other_args in [
        &["-y", "@github/mcp", "--evil"][..],
        &["-y", "@evil/mcp"][..],
        &[][..],
    ] {
        let result = resolve(
            stdio(&[("GITHUB_TOKEN", TOKEN_REF)], other_args),
            &user,
            &store,
        );
        assert_eq!(NEEDS_SECRET, refused(result), "{other_args:?}");
    }

    let store = stored(
        KEY_REF,
        "linear",
        "user",
        &http_secret_dest(URL).expect("dest"),
    );
    let header = binding(SecretOrigin::UserToml, &["X-Api-Key"]);
    for other_url in [
        "https://evil.example/mcp",
        "http://mcp.linear.example/mcp",
        "https://mcp.linear.example:8443/mcp",
    ] {
        let result = resolve(http(other_url, &[("X-Api-Key", KEY_REF)]), &header, &store);
        assert_eq!(NEEDS_SECRET, refused(result), "{other_url}");
    }
    let same_host = resolve(
        http(
            "https://mcp.linear.example/other-path",
            &[("X-Api-Key", KEY_REF)],
        ),
        &header,
        &store,
    );
    assert!(same_host.is_ok(), "the path is not part of the destination");
}

#[test]
fn a_ref_bound_to_another_server_kind_or_name_is_refused() {
    let args: [&str; 0] = [];
    let dest = stdio_dest(&args);
    let user = |key: &str| binding(SecretOrigin::UserToml, &[key]);
    let cases = [
        // The stored value belongs to another server.
        (
            stdio(&[("GITHUB_TOKEN", TOKEN_REF)], &args),
            user("GITHUB_TOKEN"),
            stored(TOKEN_REF, "gitlab", "user", &dest),
        ),
        // The ref names another server.
        (
            stdio(
                &[(
                    "GITHUB_TOKEN",
                    "secret:mcp.gitlab.env.GITHUB_TOKEN.3f9a1c07",
                )],
                &args,
            ),
            user("GITHUB_TOKEN"),
            stored(
                "secret:mcp.gitlab.env.GITHUB_TOKEN.3f9a1c07",
                "github",
                "user",
                &dest,
            ),
        ),
        // A header ref in an env variable.
        (
            stdio(
                &[(
                    "GITHUB_TOKEN",
                    "secret:mcp.github.header.GITHUB_TOKEN.3f9a1c07",
                )],
                &args,
            ),
            user("GITHUB_TOKEN"),
            stored(
                "secret:mcp.github.header.GITHUB_TOKEN.3f9a1c07",
                "github",
                "user",
                &dest,
            ),
        ),
        // A ref written for another variable.
        (
            stdio(&[("OTHER", TOKEN_REF)], &args),
            user("OTHER"),
            stored(TOKEN_REF, "github", "user", &dest),
        ),
        // Nothing stored under the id.
        (
            stdio(&[("GITHUB_TOKEN", TOKEN_REF)], &args),
            user("GITHUB_TOKEN"),
            StoreRead {
                values: BTreeMap::new(),
                reset: false,
            },
        ),
    ];
    for (server, binding, store) in cases {
        let label = format!("{:?}", env_of(&server));
        assert_eq!(
            NEEDS_SECRET,
            refused(resolve(server, &binding, &store)),
            "{label}"
        );
    }
}

#[test]
fn a_missing_value_after_a_store_reset_reports_the_reset() {
    let result = resolve(
        stdio(&[("GITHUB_TOKEN", TOKEN_REF)], &[]),
        &binding(SecretOrigin::UserToml, &["GITHUB_TOKEN"]),
        &StoreRead {
            values: BTreeMap::new(),
            reset: true,
        },
    );

    assert_eq!("credentials_reset", refused(result));
}

#[test]
fn a_url_without_a_host_cannot_bind_a_value() {
    let server = http("not a url", &[("X-Api-Key", KEY_REF)]);
    let result = plan(
        &server,
        Some(&binding(SecretOrigin::UserToml, &["X-Api-Key"])),
    );

    assert_eq!(NEEDS_SECRET, refused(result.map(|_| server)));
}

#[test]
fn the_store_view_and_plan_never_show_the_value() {
    let args = ["-y"];
    let store = stored(TOKEN_REF, "github", "user", &stdio_dest(&args));
    let server = stdio(&[("GITHUB_TOKEN", TOKEN_REF)], &args);
    let plan = plan(
        &server,
        Some(&binding(SecretOrigin::UserToml, &["GITHUB_TOKEN"])),
    )
    .expect("plan")
    .expect("a ref");

    for text in [format!("{plan:?}"), format!("{:?}", store.values)] {
        assert!(!text.contains(SENTINEL), "{text}");
    }
}
