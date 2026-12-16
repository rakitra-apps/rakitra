use super::*;

fn ssh(text: &str) -> SshAddress {
    match text.parse::<Address>() {
        Ok(Address::Ssh(ssh)) => ssh,
        other => panic!("{text}: {other:?}"),
    }
}

fn args(text: &str) -> Vec<String> {
    ssh(text)
        .ssh_args()
        .into_iter()
        .map(|arg| arg.into_string().unwrap())
        .collect()
}

#[test]
fn local_is_the_socket_on_this_machine() {
    assert_eq!("local".parse::<Address>(), Ok(Address::Local));
    assert_eq!(Address::Local.to_string(), "local");
}

#[test]
fn an_ssh_address_runs_the_bridge_with_fixed_arguments() {
    assert_eq!(
        args("ssh://deploy@prod.example.com:2222"),
        [
            "-T",
            "-x",
            "-a",
            "-o",
            "ClearAllForwardings=yes",
            "-l",
            "deploy",
            "-p",
            "2222",
            "--",
            "prod.example.com",
            "rakitra",
            "bridge"
        ]
    );
    assert_eq!(
        args("ssh://prod"),
        [
            "-T",
            "-x",
            "-a",
            "-o",
            "ClearAllForwardings=yes",
            "--",
            "prod",
            "rakitra",
            "bridge"
        ]
    );
}

#[test]
fn ip_addresses_are_passed_without_brackets() {
    assert_eq!(args("ssh://192.0.2.7").get(6).unwrap(), "192.0.2.7");
    assert_eq!(
        args("ssh://[2001:DB8::1]:22").get(8).unwrap(),
        "2001:db8::1"
    );
    assert_eq!(args("ssh://ana@[::1]").get(8).unwrap(), "::1");
}

#[test]
fn an_address_is_written_in_one_spelling() {
    for (typed, written) in [
        ("ssh://Prod.Example.COM", "ssh://prod.example.com"),
        ("SSH://prod", "ssh://prod"),
        ("ssh://ana@prod:022", "ssh://ana@prod:22"),
        ("ssh://[2001:DB8:0::1]:65535", "ssh://[2001:db8::1]:65535"),
        ("ssh://_svc@10.0.0.1:1", "ssh://_svc@10.0.0.1:1"),
        ("ssh://my_box", "ssh://my_box"),
    ] {
        let address: Address = typed.parse().unwrap();
        assert_eq!(address.to_string(), written, "{typed}");
        assert_eq!(written.parse::<Address>().unwrap(), address, "{typed}");
    }
}

#[test]
fn https_waits_for_the_proxy() {
    for text in ["https://panel.example.com", "HTTP://panel.example.com"] {
        assert_eq!(text.parse::<Address>(), Err(ParseAddressError::Https));
    }
}

#[test]
fn other_schemes_and_bare_hosts_are_refused() {
    for text in [
        "",
        "prod",
        "Local",
        "ssh:prod",
        "ftp://prod",
        "://prod",
        "ssh//prod",
    ] {
        assert_eq!(
            text.parse::<Address>(),
            Err(ParseAddressError::Scheme),
            "{text:?}"
        );
    }
}

#[test]
fn a_path_query_or_fragment_is_refused() {
    for text in [
        "ssh://prod/",
        "ssh://prod/x",
        "ssh://prod?x",
        "ssh://prod#x",
    ] {
        assert_eq!(
            text.parse::<Address>(),
            Err(ParseAddressError::Path),
            "{text}"
        );
    }
}

#[test]
fn the_user_follows_linux_rules() {
    let long = "a".repeat(32);
    assert!(format!("ssh://{long}@prod").parse::<Address>().is_ok());
    for user in [
        "",
        "Ana",
        "-ana",
        "1ana",
        "a$",
        "a b",
        "a:b",
        "a.b",
        "ä",
        &"a".repeat(33),
    ] {
        assert_eq!(
            format!("ssh://{user}@prod").parse::<Address>(),
            Err(ParseAddressError::User),
            "{user:?}"
        );
    }
}

#[test]
fn the_host_is_a_name_or_an_address() {
    let label = "a".repeat(63);
    let longest = [label.as_str(); 4].join(".");
    let longest = longest.get(..253).unwrap().trim_end_matches('.').to_owned();
    assert!(format!("ssh://{longest}").parse::<Address>().is_ok());
    assert!(format!("ssh://{label}").parse::<Address>().is_ok());
    for host in [
        "",
        "-oProxyCommand=x",
        "a-",
        "a..b",
        ".a",
        "a.",
        "a b",
        "a;b",
        "a$b",
        "ä.example",
        "1.2.3",
        "256.0.0.1",
        "01.2.3.4",
        "123",
        "[::1",
        "[::1]x",
        "[::1]]",
        "[fe80::1%eth0]",
        "[192.0.2.1]",
        "[]",
        "a@b@c",
        &"a".repeat(64),
        &format!("{longest}.a"),
    ] {
        assert_eq!(
            format!("ssh://{host}").parse::<Address>(),
            Err(ParseAddressError::Host),
            "{host:?}"
        );
    }
}

#[test]
fn the_port_is_1_to_65535_in_digits() {
    for port in ["", "0", "00", "65536", "+22", "-1", "22a", " 22", "2:2"] {
        let text = format!("ssh://prod:{port}");
        let parsed = text.parse::<Address>();
        assert!(
            matches!(
                parsed,
                Err(ParseAddressError::Port | ParseAddressError::Host)
            ),
            "{text}"
        );
    }
    assert_eq!(
        "ssh://prod:0".parse::<Address>(),
        Err(ParseAddressError::Port)
    );
    assert_eq!(
        "ssh://[::1]:x".parse::<Address>(),
        Err(ParseAddressError::Port)
    );
    assert_eq!(
        "ssh://prod:65536".parse::<Address>(),
        Err(ParseAddressError::Port)
    );
}

#[test]
fn messages_never_repeat_the_text() {
    let secret = "hunter2";
    for text in [
        format!("ssh://{secret}X@prod"),
        format!("ssh://prod/{secret}"),
        format!("ssh://{secret}$"),
        format!("ssh://prod:{secret}"),
        format!("{secret}://prod"),
        format!("https://{secret}"),
    ] {
        let error = text.parse::<Address>().unwrap_err().to_string();
        assert!(!error.contains(secret), "{error}");
        assert_ne!(error, "");
    }
}

#[test]
fn every_error_says_what_is_wrong() {
    for (error, words) in [
        (ParseAddressError::Https, "later release"),
        (ParseAddressError::Scheme, "`local`"),
        (ParseAddressError::Path, "no path"),
        (ParseAddressError::User, "user"),
        (ParseAddressError::Host, "host"),
        (ParseAddressError::Port, "port"),
    ] {
        assert!(error.to_string().contains(words), "{error}");
    }
}

#[test]
fn a_hostname_is_the_default_name() {
    assert_eq!(
        ssh("ssh://ana@Prod.Example.com:22")
            .default_name()
            .unwrap()
            .as_str(),
        "prod.example.com"
    );
    assert_eq!(
        ssh("ssh://my_box").default_name().unwrap().as_str(),
        "my_box"
    );
    for text in [
        "ssh://192.0.2.1",
        "ssh://[::1]",
        "ssh://local",
        "ssh://_box",
        "ssh://9box",
        "ssh://box_",
    ] {
        assert_eq!(ssh(text).default_name(), None, "{text}");
    }
    let long = format!("{}.b", "a".repeat(63));
    assert_eq!(ssh(&format!("ssh://{long}")).default_name(), None);
}

#[test]
fn a_remote_name_has_one_spelling() {
    for name in ["prod", "a", "prod-1", "eu.prod", "my_box", &"a".repeat(63)] {
        assert_eq!(name.parse::<RemoteName>().unwrap().as_str(), name);
    }
    for name in [
        "",
        "Prod",
        "1prod",
        "-prod",
        "prod-",
        "prod.",
        "_prod",
        "pro d",
        "pröd",
        "prod/x",
        &"a".repeat(64),
    ] {
        assert_eq!(name.parse::<RemoteName>(), Err(InvalidName), "{name:?}");
    }
    assert!(InvalidName.to_string().contains("remote name"));
}

#[test]
fn the_local_name_is_local() {
    assert!(RemoteName::local().is_local());
    assert_eq!(RemoteName::local().to_string(), LOCAL);
    assert!(!"prod".parse::<RemoteName>().unwrap().is_local());
    assert_eq!(
        format!("{:?}", RemoteName::local()),
        r#"RemoteName("local")"#
    );
}
