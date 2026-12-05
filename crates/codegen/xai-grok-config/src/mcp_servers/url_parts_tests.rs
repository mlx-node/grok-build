use super::*;

#[test]
fn query_pairs_are_read_as_written() {
    assert_eq!(
        vec![
            QueryPair {
                name: "a",
                value: Some("1"),
            },
            QueryPair {
                name: "b",
                value: None,
            },
            QueryPair {
                name: "c",
                value: Some(""),
            },
            QueryPair {
                name: "key",
                value: Some("x=y%20z"),
            },
        ],
        query_pairs_raw("https://h/p?a=1&b&c=&&key=x=y%20z#f?g=1")
    );
    assert!(query_pairs_raw("https://h/p#f?g=1").is_empty());
    assert!(query_pairs_raw("https://h/p").is_empty());
}

#[test]
fn replacing_a_query_value_keeps_every_other_byte() {
    let url = "https://h/p%20q?a=1&key=old&b=%20&key2=x&bare#frag?key=no";

    let replaced = replace_query_values(url, |name, raw| {
        (name == "key").then(|| format!("new({raw})"))
    });

    assert_eq!(
        "https://h/p%20q?a=1&key=new(old)&b=%20&key2=x&bare#frag?key=no",
        replaced
    );
    assert_eq!(url, replace_query_values(url, |_, _| None));
}

#[test]
fn a_bare_query_name_gets_the_value_it_is_given() {
    let replaced = replace_query_values("https://h/?a=1&key&&b", |name, raw| {
        assert!(!name.is_empty(), "an empty part is never passed");
        (name == "key").then(|| format!("new({raw})"))
    });

    assert_eq!("https://h/?a=1&key=new()&&b", replaced);
}

#[test]
fn a_percent_encoded_name_is_not_the_name() {
    let replaced = replace_query_values("https://h/?ke%79=v", |name, _| {
        (name == "key").then(|| "x".to_owned())
    });

    assert_eq!("https://h/?ke%79=v", replaced);
}

#[test]
fn a_query_value_round_trips_through_encoding() {
    let value = "v&x y#~+%";

    let encoded = encode_query_value(value);

    assert_eq!("v%26x%20y%23~%2B%25", encoded);
    assert_eq!(Some(value.to_owned()), decode_query_value(&encoded));
    assert_eq!(Some("a+b".to_owned()), decode_query_value("a+b"));
    assert_eq!(None, decode_query_value("%ff"));
}

#[test]
fn redact_url_hides_userinfo_query_values_fragment_and_token_path() {
    assert_eq!(
        "https://REDACTED@h/mcp/REDACTED?key=REDACTED&n#REDACTED",
        redact_url("https://u:p@h/mcp/sk-0123456789abcdef?key=v&n#t")
    );
    assert_eq!(
        "https://h/mcp?empty=&key=REDACTED",
        redact_url("https://h/mcp?empty=&key=secret:mcp.h.query.key.0a1b2c3d")
    );
    assert_eq!("https://h/mcp", redact_url("https://h/mcp"));
    assert_eq!(
        "<unparsed URL>",
        redact_url("not a url sk-0123456789abcdef")
    );
}

#[test]
fn redact_urls_in_text_replaces_a_url_inside_a_reqwest_message() {
    let text = "error sending request for url (https://h/mcp?key=sk-secret): \
                connection refused; see 'http://u:pw@other/x?t=1'";

    let redacted = redact_urls_in_text(text);

    assert!(!redacted.contains("sk-secret"), "{redacted}");
    assert!(!redacted.contains("pw"), "{redacted}");
    assert_eq!(
        "error sending request for url (https://h/mcp?key=REDACTED): connection refused; see \
         'http://REDACTED@other/x?t=REDACTED'",
        redacted
    );
    assert_eq!("no url here", redact_urls_in_text("no url here"));
}

#[test]
fn a_value_looks_like_a_token_by_its_prefix_and_length() {
    assert!(looks_like_token("sk-0123456789abcdef"));
    assert!(looks_like_token("ghp_0123456789abcdef"));
    assert!(!looks_like_token("sk-short"));
    assert!(!looks_like_token("plain-value-0123456789"));
}
