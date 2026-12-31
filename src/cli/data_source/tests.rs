//! A server's URL and its token as the flags read them: what is refused
//! before anything is opened, what is never shown, and what a server's
//! refusal of the token is answered with.

use super::*;

fn named(text: &str) -> DataSourceArgs {
    with_token(text, None)
}

fn with_token(text: &str, token: Option<&str>) -> DataSourceArgs {
    DataSourceArgs {
        data_source: Some(text.to_string()),
        data_source_token: token.map(str::to_string),
    }
}

#[test]
fn a_servers_url_is_read_as_remote_reads_one() {
    let url = named("http://127.0.0.1:9600").url().expect("a URL");
    assert_eq!(
        url.as_ref().map(Url::as_str),
        Some("http://127.0.0.1:9600/")
    );
    let none = DataSourceArgs {
        data_source: None,
        data_source_token: Some("unread".to_string()),
    };
    assert!(!none.is_named());
    assert_eq!(none.url().expect("no URL"), None);
}

#[test]
fn a_value_that_is_no_servers_url_is_refused_without_being_repeated() {
    for (text, reason) in [
        ("", "relative URL without a base"),
        ("   ", "relative URL without a base"),
        (
            "ftp://user:hunter@qf.example",
            "a server's URL starts with http:// or https://",
        ),
        (
            "https://user:hunter@qf.example/?as=other",
            "a server's URL has no query or fragment",
        ),
    ] {
        let refusal = named(text).url().expect_err("no server's URL");
        assert_eq!(
            refusal.to_string(),
            format!("--data-source: invalid server URL: {reason}"),
            "for {text:?}"
        );
    }
}

#[test]
fn a_urls_user_and_password_go_only_over_https_or_to_this_machine() {
    for text in [
        "http://reader:hunter@qf.example",
        "http://reader@qf.example:9600/lab",
        "http://:hunter@10.0.0.5:9600",
    ] {
        let refusal = named(text).url().expect_err("credentials in clear text");
        assert_eq!(
            refusal.to_string(),
            "--data-source: a server's URL carries a user or a password only over https, or \
             over http to this machine: they would go with every request in clear text",
            "for {text:?}"
        );
    }
    for text in [
        "https://reader:hunter@qf.example",
        "http://reader:hunter@127.0.0.1:9600",
        "http://reader:hunter@localhost:9600/lab",
        "http://reader:hunter@[::1]:9600",
        "http://qf.example",
        "http://10.0.0.5:9600",
    ] {
        let url = named(text).url().expect("a URL");
        assert!(url.is_some(), "for {text:?}");
    }
}

#[test]
fn neither_the_arguments_nor_what_a_preview_says_shows_a_urls_password() {
    let args = named("https://user:hunter@qf.example/lab");
    assert_eq!(
        format!("{args:?}"),
        r#"DataSourceArgs { data_source: Some("<redacted>"), data_source_token: None }"#
    );
    let sent = with_token("https://qf.example", Some("kept-to-itself"));
    assert_eq!(
        format!("{sent:?}"),
        r#"DataSourceArgs { data_source: Some("<redacted>"), data_source_token: Some("<redacted>") }"#
    );
    let url = args.url().expect("a URL").expect("named");
    assert_eq!(
        described(&url),
        "bars from the QuantForge server at https://qf.example/lab/, which nothing checks \
         against the exchange's"
    );
}

#[test]
fn a_token_is_read_as_remote_token_reads_its_own() {
    let server = "https://qf.example";
    for (given, sent) in [
        (Some("the-servers-own"), Some("the-servers-own")),
        (Some("  the-servers-own\n"), Some("the-servers-own")),
        (Some(""), None),
        (Some("   "), None),
        (None, None),
    ] {
        let args = with_token(server, given);
        assert!(args.url().expect("a URL").is_some(), "{given:?}");
        let token = args.token();
        assert_eq!(token.as_ref().map(AuthToken::expose), sent, "{given:?}");
    }
}

#[test]
fn a_token_goes_only_over_https_or_to_this_machine_and_only_one_a_header_carries() {
    for server in ["http://qf.example", "http://10.0.0.5:9600/lab"] {
        let refusal = with_token(server, Some("kept-to-itself"))
            .url()
            .expect_err("a token in clear text");
        let said = refusal.to_string();
        assert!(
            said.starts_with(
                "--data-source-token: a token goes only over https, or over http to this \
                 machine, and the server at http://"
            ) && said.ends_with(" is neither; nothing was sent"),
            "{said}"
        );
        assert!(!said.contains("kept-to-itself"), "{said}");
    }
    for server in [
        "https://qf.example",
        "http://127.0.0.1:9600",
        "http://localhost:9600",
    ] {
        let args = with_token(server, Some("kept-to-itself"));
        assert!(args.url().expect("a URL").is_some(), "{server}");
    }
    let refusal = with_token("https://qf.example", Some("two words"))
        .url()
        .expect_err("a token no header carries");
    assert_eq!(
        refusal.to_string(),
        "--data-source-token: the token is empty or holds a character other than printable \
         ASCII without spaces"
    );
    // A token is left unread where no server is named.
    let none = DataSourceArgs {
        data_source: None,
        data_source_token: Some("two words".to_string()),
    };
    assert_eq!(none.url().expect("no URL"), None);
}

#[test]
fn a_server_that_does_not_know_the_token_is_answered_with_where_to_give_it() {
    use quantforge::protocol::ErrorBody;

    let said = "this server takes a token, and the request carries none";
    let refused = reach(ClientError::Refused {
        status: 401,
        body: ErrorBody {
            code: ErrorCode::Unauthorized,
            message: said.to_string(),
            supported: None,
            limit: None,
        },
    });
    assert_eq!(
        refused.to_string(),
        format!("{said}; give the server's token with --data-source-token or QF_DATA_SOURCE_TOKEN")
    );
    // What a token may not read is not mended by another flag.
    let forbidden = reach(ClientError::Refused {
        status: 403,
        body: ErrorBody {
            code: ErrorCode::Forbidden,
            message: "this token may not read ETHUSDT".to_string(),
            supported: None,
            limit: None,
        },
    });
    assert_eq!(forbidden.to_string(), "this token may not read ETHUSDT");
}
