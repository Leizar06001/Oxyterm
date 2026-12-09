//! Transfert de l'agent SSH (ssh -A) de bout en bout : un `ssh-agent`
//! jetable contient la clé de test ; dans le terminal ouvert sur un `sshd`
//! jetable, `ssh-add -l` doit la voir à travers le canal transféré.
#![cfg(unix)]

mod common;

use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{AutoPrompter, params, start_sshd_with};
use oxyterm::shell::{self, ShellEvent};
use oxyterm::ssh::{self, AuthCache};

/// Arrête l'agent jetable à la fin du test, même en cas d'échec.
struct AgentGuard(i32);

impl Drop for AgentGuard {
    fn drop(&mut self) {
        unsafe { libc::kill(self.0, libc::SIGTERM) };
    }
}

/// Numéro du processus de l'agent dans la sortie de `ssh-agent`
/// (`SSH_AGENT_PID=1234; export SSH_AGENT_PID;`, après un saut de ligne).
fn agent_pid(stdout: &str) -> Option<i32> {
    stdout.split(['=', ';']).skip_while(|s| s.trim() != "SSH_AGENT_PID").nth(1).and_then(|p| p.trim().parse().ok())
}

#[test]
fn agent_pid_is_found() {
    let out = "SSH_AUTH_SOCK=/tmp/a/agent.sock; export SSH_AUTH_SOCK;\nSSH_AGENT_PID=4242; export SSH_AGENT_PID;\necho Agent pid 4242;\n";
    assert_eq!(agent_pid(out), Some(4242));
}

#[test]
fn agent_is_forwarded_to_the_terminal() {
    if !common::sshd_available() {
        return;
    }
    let dir = std::env::temp_dir().join(format!("oxyterm-agent-{}", std::process::id()));
    let server = start_sshd_with(
        &dir,
        "AllowAgentForwarding yes\nForceCommand env HISTFILE=/dev/null ENV= PS1='$ ' /bin/sh -i\n",
    );
    // Agent jetable, avec la clé de test (commentaire « oxyterm-test »).
    let sock = dir.join("agent.sock");
    let out = Command::new("ssh-agent").arg("-a").arg(&sock).output().expect("ssh-agent");
    assert!(out.status.success());
    let _agent = AgentGuard(agent_pid(&String::from_utf8_lossy(&out.stdout)).expect("pid de ssh-agent"));
    let added = Command::new("ssh-add").arg(dir.join("client_key")).env("SSH_AUTH_SOCK", &sock).output().unwrap();
    assert!(added.status.success(), "{}", String::from_utf8_lossy(&added.stderr));
    // SAFETY : seul test de ce fichier, avant tout thread qui lirait l'environnement.
    unsafe { std::env::set_var("SSH_AUTH_SOCK", &sock) };

    let known_hosts = dir.join("known_hosts");
    ssh::connect_session(&params(&server, "client_key", &known_hosts), &AuthCache::default(), &AutoPrompter::default())
        .expect("clé d'hôte acceptée");
    // `ssh-add -l` dans un terminal, avec ou sans transfert de l'agent.
    let run = |forward: bool| -> String {
        let mut p = params(&server, "client_key", &known_hosts);
        p.profile.forward_agent = forward;
        let h = shell::spawn_ssh(p, Arc::new(AuthCache::default()), 100, 30, Arc::new(|| {}));
        h.write(b"ssh-add -l; exit\r");
        let mut out = String::new();
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match h.events.recv_timeout(left).expect("fin de session attendue") {
                ShellEvent::Data(d) => {
                    out.push_str(&String::from_utf8_lossy(&d));
                    h.resume();
                }
                ShellEvent::Closed(_) => return out,
                ShellEvent::Prompt(_) => panic!("question inattendue :\n{out}"),
                _ => {}
            }
        }
    };
    let with = run(true);
    let without = run(false);
    server.kill_all();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(with.contains("oxyterm-test"), "clé de l'agent invisible sur le serveur :\n{with}");
    assert!(!without.contains("oxyterm-test"), "agent visible sans transfert :\n{without}");
}
