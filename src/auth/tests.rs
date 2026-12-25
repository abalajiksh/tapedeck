//! The rules that need no provider. The rest is in `tests/sign_in.rs`.

use super::*;

fn person(username: Option<&str>, email: Option<&str>) -> Person {
    let id = ExternalId {
        username: username.map(Into::into),
        email: email.map(Into::into),
        ..Default::default()
    };
    Person { id, ..Default::default() }
}

#[test]
fn a_new_account_is_named_after_what_the_provider_calls_them() {
    for (username, email, want) in [
        (Some("Alice"), None, "alice"),
        (Some("alice@example.com"), None, "alice"),
        (None, Some("Bob.B@example.com"), "bob.b"),
        (Some("Zoë Müller"), None, "zoë-müller"),
        (Some("../../etc/passwd"), None, "etc-passwd"),
        (Some("a  /  b"), None, "a-b"),
        (Some("///"), None, "listener"),
        (None, None, "listener"),
    ] {
        assert_eq!(username_from(&person(username, email)), want, "{username:?} {email:?}");
    }
}

#[test]
fn a_group_matches_by_its_dn_or_its_short_name_and_not_by_part_of_one() {
    let have = ["cn=Admins,ou=groups,dc=example,dc=com".to_string(), "listeners".to_string()];
    let is = |w: &str| in_one_of(&have, &[w.to_string()]);
    assert!(is("admins") && is("CN=admins,ou=groups,dc=example,dc=com") && is("Listeners"));
    assert!(!is("admin") && !is("groups") && !is("example") && !is(""));
}

#[test]
fn only_a_path_on_this_site_is_one() {
    assert!(is_local_path("/") && is_local_path("/history?p=2#x"));
    for bad in ["", "history", "//evil", "/\\evil", "https://evil", "/\n/evil", "/a\\b"] {
        assert!(!is_local_path(bad), "{bad:?}");
    }
}
