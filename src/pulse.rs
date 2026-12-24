//! Dopo una sospensione o un cambio di rete i collegamenti vecchi sono morti, ma nessuno lo dice:
//! qui ce ne si accorge, così gli account si ricollegano subito invece di aspettare.

use std::net::{IpAddr, UdpSocket};
use std::sync::OnceLock;
use std::time::{Duration, SystemTime};

use tokio::sync::watch;

const BEAT: Duration = Duration::from_secs(3);
/// Oltre questo ritardo tra due battiti il computer dormiva.
const ASLEEP: Duration = Duration::from_secs(30);

/// L'indirizzo con cui si esce in rete, o niente se la rete manca. Non spedisce nulla.
fn route() -> Option<IpAddr> {
    let out = |from: &str, to: &str| {
        let socket = UdpSocket::bind(from).ok()?;
        socket.connect(to).ok()?;
        socket.local_addr().ok().map(|a| a.ip()).filter(|ip| !ip.is_unspecified())
    };
    out("0.0.0.0:0", "1.1.1.1:443").or_else(|| out("[::]:0", "[2606:4700:4700::1111]:443"))
}

pub fn online() -> bool {
    route().is_some()
}

struct Watch {
    seen: SystemTime,
    route: Option<IpAddr>,
}

impl Watch {
    /// Vero se da adesso conviene ricollegarsi.
    fn look(&mut self, now: SystemTime, route: Option<IpAddr>) -> bool {
        // Se l'orologio viene spostato indietro non c'è stata nessuna sospensione.
        let slept = now.duration_since(self.seen).is_ok_and(|gap| gap > ASLEEP);
        let moved = route.is_some() && route != self.route;
        self.seen = now;
        self.route = route;
        route.is_some() && (slept || moved)
    }
}

/// Cambia a ogni risveglio e a ogni ritorno della rete.
pub fn listen() -> watch::Receiver<u64> {
    static BEATS: OnceLock<watch::Sender<u64>> = OnceLock::new();
    let sender = BEATS.get_or_init(|| {
        let sender = watch::Sender::new(0);
        let beats = sender.clone();
        std::thread::spawn(move || {
            let mut watch = Watch { seen: SystemTime::now(), route: route() };
            loop {
                std::thread::sleep(BEAT);
                if watch.look(SystemTime::now(), route()) {
                    eprintln!("rete: risveglio o cambio di rete, ricollego");
                    beats.send_modify(|n| *n += 1);
                }
            }
        });
        sender
    });
    sender.subscribe()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn risveglio_e_cambio_di_rete() {
        let start = SystemTime::now();
        let at = |secs| start + Duration::from_secs(secs);
        let home = Some(IpAddr::from([192, 168, 1, 5]));
        let phone = Some(IpAddr::from([172, 20, 10, 2]));
        let mut watch = Watch { seen: start, route: home };
        assert!(!watch.look(at(3), home));
        assert!(!watch.look(at(6), None), "senza rete è inutile provare");
        assert!(watch.look(at(9), home), "la rete è tornata, anche con lo stesso indirizzo");
        assert!(watch.look(at(12), phone), "un'altra rete");
        assert!(!watch.look(at(15), phone));
        assert!(watch.look(at(4000), phone), "il computer dormiva");
        assert!(!watch.look(at(100), phone), "orologio spostato indietro");
        // Sveglio ma ancora senza Wi-Fi: si riparte quando arriva.
        assert!(!watch.look(at(9000), None));
        assert!(watch.look(at(9003), phone));
    }
}
