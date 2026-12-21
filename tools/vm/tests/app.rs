//! Runs the `rakitra-vm-app` binary itself, against a listener the test
//! binds first, so nothing waits for a server to come up.

#[cfg(test)]
mod app {
    use std::net::{Ipv4Addr, TcpListener, TcpStream};
    use std::process::Command;
    use std::thread;

    use rakitra_vm::app::{BODY, answer};

    const APP: &str = env!("CARGO_BIN_EXE_rakitra-vm-app");

    #[test]
    fn get_prints_the_status_and_the_body_of_the_answer() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            answer(&mut stream)
        });

        let output = Command::new(APP)
            .args(["get", &addr.to_string(), "web.test"])
            .env_remove("PORT")
            .output()
            .unwrap();

        // A binary that never connected must not leave the server waiting.
        let _ = TcpStream::connect(addr);
        let answered = server.join().unwrap();
        assert_eq!(output.status.code(), Some(0));
        answered.unwrap();
        assert_eq!(
            String::from_utf8(output.stdout).unwrap(),
            format!("200\n{BODY}")
        );
    }

    #[test]
    fn serve_without_a_port_fails_with_the_reason() {
        let output = Command::new(APP)
            .arg("serve")
            .env_remove("PORT")
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1));
        assert_eq!(output.stdout, b"error: PORT is not set\n");
    }

    #[test]
    fn no_arguments_fail_with_the_usage() {
        let output = Command::new(APP).output().unwrap();
        assert_eq!(output.status.code(), Some(1));
        assert_eq!(
            output.stdout,
            b"error: usage: rakitra-vm-app serve | rakitra-vm-app get ADDR HOST [PATH [ENCODING]]\n"
        );
    }
}
