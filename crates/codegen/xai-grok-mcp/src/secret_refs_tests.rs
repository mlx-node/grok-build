use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use xai_acp_lib::acp;
use xai_grok_config::mcp_servers::{
    RefPlace, SecretBinding, SecretOrigin, SecretRef, http_secret_dest, stdio_secret_dest,
};
use xai_grok_secrets::StoredValue;
use zeroize::Zeroizing;

use super::{NEEDS_SECRET, Plan, StoreRead, apply, plan};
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
    stored_values(&[(id_ref, SENTINEL)], server, origin, dest)
}

/// `(ref, value)` pairs stored for one server, origin and destination.
fn stored_values(refs: &[(&str, &str)], server: &str, origin: &str, dest: &str) -> StoreRead {
    StoreRead {
        values: refs
            .iter()
            .map(|&(id_ref, value)| {
                (
                    SecretRef::parse(id_ref).expect("ref").id(),
                    StoredValue {
                        value: Zeroizing::new(value.to_owned()),
                        origin: origin.to_owned(),
                        server: server.to_owned(),
                        dest: dest.to_owned(),
                        created_at: 1,
                    },
                )
            })
            .collect(),
        reset: false,
    }
}

fn at_places(origin: SecretOrigin, places: impl IntoIterator<Item = RefPlace>) -> SecretBinding {
    SecretBinding {
        origin,
        ref_places: places.into_iter().collect(),
    }
}

fn args_of(server: &acp::McpServer) -> Vec<String> {
    let acp::McpServer::Stdio(stdio) = server else {
        panic!("stdio");
    };
    stdio.args.clone()
}

fn url_of(server: &acp::McpServer) -> String {
    let acp::McpServer::Http(http) = server else {
        panic!("http");
    };
    http.url.clone()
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
    apply(server, &plan, store).map(|resolved| resolved.server)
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

    let resolved = apply(server, &plan, &store).expect("resolves");

    let values: Vec<&str> = resolved.values.iter().map(|value| value.as_str()).collect();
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

const ARG_REF: &str = "secret:mcp.github.arg.2.0badc0de";
const QUERY_REF: &str = "secret:mcp.linear.query.key.c0ffee02";

#[test]
fn an_arg_ref_resolves_into_its_argument() {
    let args = ["--k", ARG_REF, "--mode", "read"];
    let store = stored(ARG_REF, "github", "user", &stdio_dest(&args));

    let plan = plan(
        &stdio(&[], &args),
        Some(&at_places(SecretOrigin::UserToml, [RefPlace::Arg(2)])),
    )
    .expect("plans")
    .expect("a ref to resolve");
    let resolved = apply(stdio(&[], &args), &plan, &store).expect("resolves");

    assert_eq!(
        vec!["--k", SENTINEL, "--mode", "read"],
        args_of(&resolved.server)
    );
    let values: Vec<&str> = resolved.values.iter().map(|value| value.as_str()).collect();
    assert_eq!(vec![SENTINEL], values);
}

#[test]
fn a_ref_moved_to_another_argument_does_not_resolve() {
    let args = ["--k", "--v", ARG_REF];
    let store = stored(ARG_REF, "github", "user", &stdio_dest(&args));

    let result = resolve(
        stdio(&[], &args),
        &at_places(SecretOrigin::UserToml, [RefPlace::Arg(3)]),
        &store,
    );

    let detail = match &result {
        Err(McpError::Credentials { detail, .. }) => detail.clone(),
        _ => String::new(),
    };
    assert_eq!(NEEDS_SECRET, refused(result));
    assert!(detail.contains("argument 3"), "{detail}");
}

#[test]
fn a_query_ref_resolves_percent_encoded_and_the_rest_is_byte_identical() {
    let url = format!("{URL}?a=1&key={QUERY_REF}&b=%20#f");
    let dest = http_secret_dest(&url).expect("dest");
    let store = stored_values(&[(QUERY_REF, "v&x")], "linear", "user", &dest);
    let binding = at_places(SecretOrigin::UserToml, [RefPlace::Query("key".to_owned())]);
    let server = http(&url, &[]);
    let plan = plan(&server, Some(&binding))
        .expect("plans")
        .expect("a ref to resolve");

    let resolved = apply(server, &plan, &store).expect("resolves");

    assert_eq!(
        format!("{URL}?a=1&key=v%26x&b=%20#f"),
        url_of(&resolved.server)
    );
    assert!(resolved.url_carries_secret);
    assert_eq!(None, resolved.working_dir);
}

#[test]
fn a_query_parameter_written_twice_gets_each_its_own_value() {
    const SECOND_REF: &str = "secret:mcp.linear.query.key.c0ffee03";
    let url = format!("{URL}?key={QUERY_REF}&key={SECOND_REF}");
    let dest = http_secret_dest(&url).expect("dest");
    let store = stored_values(
        &[(QUERY_REF, "first"), (SECOND_REF, "second")],
        "linear",
        "user",
        &dest,
    );

    let resolved = resolve(
        http(&url, &[]),
        &at_places(SecretOrigin::UserToml, [RefPlace::Query("key".to_owned())]),
        &store,
    )
    .expect("resolves");

    assert_eq!(format!("{URL}?key=first&key=second"), url_of(&resolved));
}

/// The detail of a `needs_secret` refusal, after checking it is one.
fn needs_secret_detail(result: Result<Option<Plan>, McpError>) -> String {
    match result {
        Err(McpError::Credentials {
            failure, detail, ..
        }) if failure.status == NEEDS_SECRET => detail,
        Err(error) => panic!("expected needs_secret, got {error}"),
        Ok(plan) => panic!("expected needs_secret, got {plan:?}"),
    }
}

/// A `${VAR}` whose value holds a `#` ends the query before a written query ref: the server is
/// refused, never contacted without the value.
#[test]
fn a_query_ref_cut_off_by_a_fragment_after_expansion_is_refused() {
    let binding = at_places(SecretOrigin::UserToml, [RefPlace::Query("key".to_owned())]);
    let server = http(&format!("{URL}?region=eu#1&key={QUERY_REF}"), &[]);

    let detail = needs_secret_detail(plan(&server, Some(&binding)));

    assert!(detail.contains("URL query parameter key"), "{detail}");
}

/// A `${VAR}` in the path whose value holds a `?` moves where the query starts: the written ref
/// is no longer the value of its parameter, so the server is refused.
#[test]
fn a_query_ref_moved_by_a_question_mark_in_the_path_is_refused() {
    let binding = at_places(SecretOrigin::UserToml, [RefPlace::Query("key".to_owned())]);
    for path in ["a?x", "a?x=1"] {
        let server = http(
            &format!("https://mcp.linear.example/{path}/mcp?key={QUERY_REF}"),
            &[],
        );

        let detail = needs_secret_detail(plan(&server, Some(&binding)));

        assert!(
            detail.contains("URL query parameter key"),
            "{path}: {detail}"
        );
    }
}

#[test]
fn a_header_only_server_is_not_authenticated_by_its_url() {
    let dest = http_secret_dest(URL).expect("dest");
    let server = http(URL, &[("X-Api-Key", KEY_REF)]);
    let plan = plan(
        &server,
        Some(&binding(SecretOrigin::UserToml, &["X-Api-Key"])),
    )
    .expect("plans")
    .expect("a ref to resolve");

    let resolved =
        apply(server, &plan, &stored(KEY_REF, "linear", "user", &dest)).expect("resolves");

    assert!(!resolved.url_carries_secret);
}

#[test]
fn a_stdio_server_with_stored_values_runs_in_its_origins_folder() {
    let home = xai_dirs::home_dir().expect("the test HOME");
    let cases = [
        (SecretOrigin::UserToml, home),
        (
            SecretOrigin::ProjectToml {
                root: PathBuf::from("/work/repo"),
            },
            PathBuf::from("/work/repo"),
        ),
        (
            SecretOrigin::Plugin {
                id: "user/0a1b2c3d/github".to_owned(),
                root: PathBuf::from("/plugins/github"),
            },
            PathBuf::from("/plugins/github"),
        ),
    ];
    for (origin, folder) in cases {
        let server = stdio(&[("GITHUB_TOKEN", TOKEN_REF)], &[]);

        let plan = plan(&server, Some(&binding(origin.clone(), &["GITHUB_TOKEN"])))
            .expect("plans")
            .expect("a ref to resolve");

        assert_eq!(Some(folder), plan.working_dir, "{origin:?}");
    }
}
