//! Surveillance d'un serveur Linux sous son terminal : processeur, mémoire,
//! disque, charge et durée de fonctionnement, lus dans `/proc` toutes les
//! quelques secondes par une connexion SSH à part.
//!
//! Cette connexion réutilise les identifiants déjà donnés au terminal et ne
//! pose jamais de question : si elle en aurait besoin (code à usage unique,
//! clé inconnue…), la surveillance est simplement indisponible.

use std::io::Read;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

use crate::prompt::NoPrompt;
use crate::session::Notify;
use crate::ssh::{self, AuthCache, ConnectParams};

/// Intervalle entre deux relevés.
pub const PERIOD: Duration = Duration::from_secs(3);

/// Commande lancée sur le serveur ; chaque bloc est précédé d'un repère.
const COMMAND: &str = "LC_ALL=C; echo @L; cat /proc/loadavg; echo @U; cat /proc/uptime; echo @M; \
grep -E '^(MemTotal|MemAvailable):' /proc/meminfo; echo @C; head -n1 /proc/stat; \
echo @D; df -Pk / | tail -n1; echo @N; nproc 2>/dev/null || grep -c ^processor /proc/cpuinfo";

/// Relevé.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Stats {
    pub load: [f64; 3],
    /// Occupation du processeur depuis le relevé précédent (absente au premier).
    pub cpu: Option<f64>,
    pub mem_total: u64,
    pub mem_available: u64,
    pub disk_total: u64,
    pub disk_used: u64,
    pub uptime: Duration,
    pub cores: u32,
}

impl Stats {
    pub fn mem_used(&self) -> u64 {
        self.mem_total.saturating_sub(self.mem_available)
    }
}

/// Compteurs du processeur : (actif, total), pour calculer l'occupation.
pub type CpuTicks = (u64, u64);

/// Lit la sortie de [`COMMAND`]. `None` si `/proc` manque (BSD, routeur…).
pub fn parse(output: &str, prev: Option<CpuTicks>) -> Option<(Stats, Option<CpuTicks>)> {
    let mut s = Stats::default();
    let mut section = "";
    let mut ticks = None;
    let mut seen_load = false;
    for line in output.lines() {
        if let Some(tag) = line.strip_prefix('@') {
            section = match tag {
                "L" | "U" | "M" | "C" | "D" | "N" => tag,
                _ => "",
            };
            continue;
        }
        let fields: Vec<&str> = line.split_whitespace().collect();
        match section {
            "L" if fields.len() >= 3 => {
                for (i, f) in fields.iter().take(3).enumerate() {
                    s.load[i] = f.parse().ok()?;
                }
                seen_load = true;
            }
            "U" => {
                if let Some(v) = fields.first().and_then(|f| f.parse::<f64>().ok()) {
                    s.uptime = Duration::from_secs_f64(v.max(0.0));
                }
            }
            "M" if fields.len() >= 2 => {
                let kb: u64 = fields[1].parse().unwrap_or(0);
                match fields[0] {
                    "MemTotal:" => s.mem_total = kb * 1024,
                    "MemAvailable:" => s.mem_available = kb * 1024,
                    _ => {}
                }
            }
            "C" if fields.first() == Some(&"cpu") => {
                let v: Vec<u64> = fields[1..].iter().filter_map(|f| f.parse().ok()).collect();
                if v.len() >= 4 {
                    let total: u64 = v.iter().sum();
                    // Inactif : idle + iowait.
                    let idle = v[3] + v.get(4).copied().unwrap_or(0);
                    let now = (total - idle, total);
                    if let Some((a0, t0)) = prev
                        && now.1 > t0
                    {
                        s.cpu = Some(((now.0.saturating_sub(a0)) as f64 / (now.1 - t0) as f64 * 100.0).clamp(0.0, 100.0));
                    }
                    ticks = Some(now);
                }
            }
            "D" if fields.len() >= 4 => {
                s.disk_total = fields[1].parse::<u64>().unwrap_or(0) * 1024;
                s.disk_used = fields[2].parse::<u64>().unwrap_or(0) * 1024;
            }
            "N" => {
                if let Some(n) = fields.first().and_then(|f| f.parse().ok()) {
                    s.cores = n;
                }
            }
            _ => {}
        }
    }
    seen_load.then_some((s, ticks))
}

pub enum MonitorEvent {
    Stats(Stats),
    /// Surveillance impossible (la barre se cache) : raison.
    Unavailable(String),
}

pub struct Monitor {
    pub events: Receiver<MonitorEvent>,
    stop: Arc<AtomicBool>,
}

impl Drop for Monitor {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl Monitor {
    pub fn spawn(params: ConnectParams, cache: Arc<AuthCache>, notify: Notify) -> Self {
        let (tx, events) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        thread::Builder::new()
            .name("surveillance".into())
            .spawn(move || run(params, cache, tx, flag, notify))
            .expect("création du thread de surveillance");
        Self { events, stop }
    }
}

fn run(params: ConnectParams, cache: Arc<AuthCache>, tx: Sender<MonitorEvent>, stop: Arc<AtomicBool>, notify: Notify) {
    let fail = |msg: String| {
        let _ = tx.send(MonitorEvent::Unavailable(msg));
        notify();
    };
    let sess = match ssh::connect_session(&params, &cache, &NoPrompt) {
        Ok(s) => s,
        Err(e) => return fail(format!("connexion de surveillance impossible : {e:#}")),
    };
    sess.set_timeout(15_000);
    let mut prev = None;
    let mut next = Instant::now();
    while !stop.load(Ordering::Relaxed) {
        if Instant::now() < next {
            thread::sleep(Duration::from_millis(200));
            continue;
        }
        next = Instant::now() + PERIOD;
        let mut out = String::new();
        let res = sess.channel_session().and_then(|mut ch| {
            // Par `sh -c` : fonctionne aussi si le shell du compte est fish ou tcsh.
            ch.exec(&format!("sh -c {}", crate::remote::sh_quote(COMMAND)))?;
            let _ = ch.read_to_string(&mut out);
            let _ = ch.wait_close();
            Ok(())
        });
        if let Err(e) = res {
            return fail(format!("surveillance interrompue : {}", ssh::describe(&e)));
        }
        match parse(&out, prev) {
            Some((stats, ticks)) => {
                prev = ticks;
                if tx.send(MonitorEvent::Stats(stats)).is_err() {
                    break;
                }
                notify();
            }
            None => return fail("le serveur n'a pas de /proc (pas un système Linux)".into()),
        }
    }
    let _ = sess.disconnect(None, "Fin de la surveillance", None);
}

/// Durée lisible : « 3 j 4 h », « 5 h 12 min », « 7 min ».
pub fn format_uptime(d: Duration) -> String {
    let m = d.as_secs() / 60;
    let (days, hours, mins) = (m / 1440, (m / 60) % 24, m % 60);
    if days > 0 {
        format!("{days} j {hours} h")
    } else if hours > 0 {
        format!("{hours} h {mins:02} min")
    } else {
        format!("{mins} min")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "@L\n0.52 0.40 0.31 1/234 5678\n@U\n273600.12 1000.0\n@M\nMemTotal:        8000000 kB\nMemAvailable:    6000000 kB\n@C\ncpu  100 0 100 700 100 0 0 0 0 0\n@D\n/dev/sda1 30000000 12000000 18000000 40% /\n@N\n4\n";

    #[test]
    fn parses_proc_and_computes_cpu() {
        let (s, ticks) = parse(SAMPLE, None).unwrap();
        assert_eq!(s.load, [0.52, 0.40, 0.31]);
        assert_eq!(s.mem_total, 8_000_000 * 1024);
        assert_eq!(s.mem_used(), 2_000_000 * 1024);
        assert_eq!(s.disk_used, 12_000_000 * 1024);
        assert_eq!(s.cores, 4);
        assert_eq!(s.cpu, None, "pas encore de relevé précédent");
        assert_eq!(format_uptime(s.uptime), "3 j 4 h");
        assert_eq!(ticks, Some((200, 1000)));
        // 100 tics de plus, dont 50 actifs : 50 %.
        let next = SAMPLE.replace("cpu  100 0 100 700 100", "cpu  150 0 100 750 100");
        let (s, _) = parse(&next, ticks).unwrap();
        assert_eq!(s.cpu, Some(50.0));
    }

    #[test]
    fn without_proc_there_is_nothing() {
        assert!(parse("@L\ncat: /proc/loadavg: No such file or directory\n@N\n2\n", None).is_none());
        assert!(parse("", None).is_none());
        assert_eq!(format_uptime(Duration::from_secs(7 * 60)), "7 min");
        assert_eq!(format_uptime(Duration::from_secs(5 * 3600 + 120)), "5 h 02 min");
    }
}
