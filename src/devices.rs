//! Microfono, altoparlanti e fotocamera: quelli scelti nelle impostazioni, altrimenti quelli del sistema.

use std::sync::{Mutex, MutexGuard};

use anyhow::{Context, Result};
use cpal::traits::{DeviceTrait, HostTrait};

use crate::store::Store;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Microphone,
    Speaker,
    Camera,
}

impl Kind {
    pub const ALL: [Self; 3] = [Self::Microphone, Self::Speaker, Self::Camera];

    fn key(self) -> &'static str {
        match self {
            Self::Microphone => "device_microphone",
            Self::Speaker => "device_speaker",
            Self::Camera => "device_camera",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::Microphone => t!("Microfono", "Microphone"),
            Self::Speaker => t!("Altoparlanti", "Speakers"),
            Self::Camera => t!("Fotocamera", "Camera"),
        }
    }
}

/// Il nome si tiene insieme al codice, per dire quale manca quando è scollegato.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Device {
    pub id: String,
    pub name: String,
}

/// Valgono per tutta l'app: anche chi suona un vocale deve sapere dove.
static CHOSEN: Mutex<[Option<Device>; 3]> = Mutex::new([None, None, None]);
static FOUND: Mutex<[Vec<Device>; 3]> = Mutex::new([Vec::new(), Vec::new(), Vec::new()]);

fn locked<T>(what: &Mutex<T>) -> MutexGuard<'_, T> {
    what.lock().unwrap_or_else(|p| p.into_inner())
}

pub fn load(store: &Store) {
    for kind in Kind::ALL {
        let saved = store.setting(kind.key()).unwrap_or_default();
        locked(&CHOSEN)[kind as usize] = saved.split_once('\n').map(|(id, name)| Device { id: id.into(), name: name.into() });
    }
}

/// Niente vuol dire quello del sistema.
pub fn choose(store: &Store, kind: Kind, device: Option<Device>) -> Result<()> {
    store.set_setting(kind.key(), &device.as_ref().map(|d| format!("{}\n{}", d.id, d.name)).unwrap_or_default())?;
    locked(&CHOSEN)[kind as usize] = device;
    Ok(())
}

pub fn chosen(kind: Kind) -> Option<Device> {
    locked(&CHOSEN)[kind as usize].clone()
}

/// L'elenco dell'ultima ricerca.
pub fn found(kind: Kind) -> Vec<Device> {
    locked(&FOUND)[kind as usize].clone()
}

/// Cerca i dispositivi senza fermare la finestra: su alcuni computer ci vuole qualche secondo.
pub fn refresh(done: impl FnOnce() + Send + 'static) {
    std::thread::spawn(move || {
        for kind in Kind::ALL {
            let new = search(kind);
            locked(&FOUND)[kind as usize] = new;
        }
        done();
    });
}

/// Per la dimostrazione.
pub fn pretend(devices: [Vec<Device>; 3]) {
    *locked(&FOUND) = devices;
}

fn search(kind: Kind) -> Vec<Device> {
    let host = cpal::default_host();
    let all: Vec<cpal::Device> = match kind {
        Kind::Microphone => host.input_devices().map(Iterator::collect).unwrap_or_default(),
        Kind::Speaker => host.output_devices().map(Iterator::collect).unwrap_or_default(),
        Kind::Camera => return tidy(crate::camera::list()),
    };
    let named = |device: &cpal::Device| {
        let id = device.id().ok()?;
        useful(&format!("{:?}", id.host()), id.id()).then_some(())?;
        Some(Device { id: id.to_string(), name: device.description().ok()?.name().trim().to_string() })
    };
    tidy(all.iter().filter_map(named).collect())
}

/// Toglie dall'elenco ciò che non è un dispositivo vero.
fn useful(host: &str, id: &str) -> bool {
    match host {
        // Le altre voci di ALSA sono modi diversi di aprire le stesse schede.
        "Alsa" => id.starts_with("plughw:"),
        // Riascoltare ciò che esce dagli altoparlanti non è un microfono.
        "PulseAudio" => !id.ends_with(".monitor"),
        // Il Mac ne crea di temporanei quando più app usano l'audio.
        "CoreAudio" => !id.contains("DefaultDeviceAggregate") && !id.contains("VPAUAggregate"),
        _ => true,
    }
}

/// Due dispositivi con lo stesso nome si distinguono con un numero.
fn tidy(devices: Vec<Device>) -> Vec<Device> {
    let mut out: Vec<Device> = Vec::with_capacity(devices.len());
    for mut device in devices {
        if out.iter().any(|d| d.id == device.id) {
            continue;
        }
        if device.name.is_empty() {
            device.name = t!("Senza nome", "Unnamed").into();
        }
        let plain = device.name.clone();
        let mut number = 2;
        while out.iter().any(|d| d.name == device.name) {
            device.name = format!("{plain} {number}");
            number += 1;
        }
        out.push(device);
    }
    out
}

/// Quello scelto, se è collegato.
fn wanted(host: &cpal::Host, kind: Kind) -> Option<cpal::Device> {
    host.device_by_id(&chosen(kind)?.id.parse().ok()?)
}

pub fn microphone() -> Result<cpal::Device> {
    let host = cpal::default_host();
    wanted(&host, Kind::Microphone).or_else(|| host.default_input_device()).context(t!("Nessun microfono trovato", "No microphone found"))
}

pub fn speaker() -> Result<cpal::Device> {
    let host = cpal::default_host();
    wanted(&host, Kind::Speaker).or_else(|| host.default_output_device()).context(t!("Nessuna uscita audio", "No audio output"))
}

/// Che cosa si userebbe adesso: se cambia durante una chiamata, l'audio va riaperto.
/// Senza una scelta, sul Mac il cambio lo segue già il sistema.
pub fn in_use() -> [String; 2] {
    let name = |kind, find: fn() -> Result<cpal::Device>| {
        if cfg!(target_os = "macos") && chosen(kind).is_none() {
            // Conta solo se c'è: un microfono collegato durante la chiamata va aperto.
            return if find().is_ok() { "sistema".into() } else { String::new() };
        }
        find().ok().and_then(|d| d.id().ok()).map(|id| id.to_string()).unwrap_or_default()
    };
    [name(Kind::Microphone, microphone), name(Kind::Speaker, speaker)]
}

/// Il codice del Mac del dispositivo scelto, senza il nome del sistema audio davanti.
#[cfg(target_os = "macos")]
pub fn mac_name(kind: Kind) -> Option<String> {
    Some(chosen(kind)?.id.split_once(':')?.1.to_string())
}

/// Il numero con cui il componente audio del Mac conosce il dispositivo scelto, se è collegato.
#[cfg(target_os = "macos")]
pub fn mac_number(kind: Kind) -> Option<u32> {
    use objc2_core_audio as ca;
    use std::ptr::NonNull;
    let name = objc2_core_foundation::CFString::from_str(&mac_name(kind)?);
    let name: *const objc2_core_foundation::CFString = &*name;
    let mut address = ca::AudioObjectPropertyAddress {
        mSelector: ca::kAudioHardwarePropertyTranslateUIDToDevice,
        mScope: ca::kAudioObjectPropertyScopeGlobal,
        mElement: ca::kAudioObjectPropertyElementMain,
    };
    let (mut number, mut size) = (0u32, size_of::<u32>() as u32);
    // SAFETY: i puntatori sono a variabili vive per tutta la chiamata, con le misure dichiarate.
    let code = unsafe {
        ca::AudioObjectGetPropertyData(
            ca::kAudioObjectSystemObject as u32,
            NonNull::from(&mut address),
            size_of_val(&name) as u32,
            (&raw const name).cast(),
            NonNull::from(&mut size),
            NonNull::from(&mut number).cast(),
        )
    };
    (code == 0 && number != 0).then_some(number)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(id: &str, name: &str) -> Device {
        Device { id: id.into(), name: name.into() }
    }

    #[test]
    fn i_nomi_uguali_si_distinguono() {
        let list = tidy(vec![device("a", "Cuffie"), device("b", "Cuffie"), device("a", "Cuffie"), device("c", "Cuffie")]);
        assert_eq!(list, [device("a", "Cuffie"), device("b", "Cuffie 2"), device("c", "Cuffie 3")]);
    }

    #[test]
    fn restano_solo_i_dispositivi_veri() {
        assert!(useful("Alsa", "plughw:CARD=PCH,DEV=0") && !useful("Alsa", "dmix:CARD=PCH,DEV=0"));
        assert!(useful("PulseAudio", "alsa_input.usb") && !useful("PulseAudio", "alsa_output.pci.monitor"));
        assert!(useful("CoreAudio", "BuiltInMicrophoneDevice") && !useful("CoreAudio", "CADefaultDeviceAggregate-12-0"));
        assert!(useful("Wasapi", "{0.0.1}"));
    }

    #[test]
    fn la_scelta_si_ricorda_e_senza_dispositivo_si_usa_quello_del_sistema() {
        let store = Store::in_memory().unwrap();
        choose(&store, Kind::Camera, Some(device("x", "Webcam"))).unwrap();
        *locked(&CHOSEN) = [None, None, None];
        load(&store);
        assert_eq!(chosen(Kind::Camera), Some(device("x", "Webcam")));
        choose(&store, Kind::Camera, None).unwrap();
        load(&store);
        assert_eq!(chosen(Kind::Camera), None);
    }

    /// Elenca i dispositivi di questo computer, senza accenderli.
    #[test]
    #[ignore = "dipende dal computer"]
    fn dispositivi_veri() {
        for kind in Kind::ALL {
            let list = search(kind);
            println!("{kind:?}: {}", list.len());
            for device in &list {
                assert!(!device.id.is_empty() && !device.name.is_empty());
                #[cfg(target_os = "macos")]
                if kind != Kind::Camera {
                    locked(&CHOSEN)[kind as usize] = Some(device.clone());
                    assert!(mac_number(kind).is_some(), "il Mac riconosce il codice");
                    assert_eq!(in_use()[kind as usize], device.id);
                    locked(&CHOSEN)[kind as usize] = None;
                }
            }
        }
    }
}
