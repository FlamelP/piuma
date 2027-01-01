//! Le immagini dello schermo su Linux, da PipeWire. La libreria si cerca quando serve: dove non c'è, Piuma si apre lo stesso.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::os::fd::{IntoRawFd, OwnedFd};
use std::ptr::null_mut;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use libloading::Library;

/// Quello che PipeWire dice a chi guarda: la misura, i byte per riga, i punti e se il rosso viene prima.
pub type Show = Box<dyn Fn((u32, u32), usize, &[u8], bool) + Send + Sync>;

const ID: u32 = 3;
const RECTANGLE: u32 = 10;
const FRACTION: u32 = 11;
const OBJECT: u32 = 15;
const CHOICE: u32 = 19;
const OBJECT_FORMAT: u32 = 0x40003;
/// I parametri: i formati che si accettano, e quello scelto.
const WANTED: u32 = 3;
const CHOSEN: u32 = 4;
const MEDIA_TYPE: u32 = 1;
const MEDIA_SUBTYPE: u32 = 2;
const VIDEO_FORMAT: u32 = 0x20001;
const VIDEO_SIZE: u32 = 0x20003;
const VIDEO_RATE: u32 = 0x20004;
const RANGE: u32 = 1;
const ENUM: u32 = 3;
const RGBX: u32 = 7;
const BGRX: u32 = 8;
const RGBA: u32 = 11;
const BGRA: u32 = 12;
/// Collega da solo, e mette i dati in memoria.
const FLAGS: u32 = 1 | 1 << 2;

/// Gli oggetti di PipeWire, di cui si conosce solo l'indirizzo.
type Thing = *mut c_void;

#[repr(C)]
struct Chunk {
    offset: u32,
    size: u32,
    stride: i32,
    flags: i32,
}

#[repr(C)]
struct Data {
    kind: u32,
    flags: u32,
    fd: i64,
    map_offset: u32,
    max_size: u32,
    data: *const u8,
    chunk: *const Chunk,
}

#[repr(C)]
struct SpaBuffer {
    metas_count: u32,
    datas_count: u32,
    metas: Thing,
    datas: *const Data,
}

#[repr(C)]
struct Buffer {
    buffer: *const SpaBuffer,
}

/// Le chiamate di ritorno, nell'ordine di `struct pw_stream_events`, versione 0.
#[repr(C)]
struct Events {
    version: u32,
    destroy: Option<unsafe extern "C" fn(Thing)>,
    state_changed: Option<unsafe extern "C" fn(Thing, c_int, c_int, *const c_char)>,
    control_info: Option<unsafe extern "C" fn(Thing, u32, Thing)>,
    io_changed: Option<unsafe extern "C" fn(Thing, u32, Thing, u32)>,
    param_changed: Option<unsafe extern "C" fn(Thing, u32, *const u32)>,
    add_buffer: Option<unsafe extern "C" fn(Thing, Thing)>,
    remove_buffer: Option<unsafe extern "C" fn(Thing, Thing)>,
    process: Option<unsafe extern "C" fn(Thing)>,
    drained: Option<unsafe extern "C" fn(Thing)>,
}

static EVENTS: Events = Events { version: 0, destroy: None, state_changed: Some(state_changed), control_info: None, io_changed: None, param_changed: Some(param_changed), add_buffer: None, remove_buffer: None, process: Some(process), drained: None };

macro_rules! library {
    ($($field:ident: $name:literal fn($($arg:ty),*) $(-> $out:ty)?;)*) => {
        struct Api {
            $($field: unsafe extern "C" fn($($arg),*) $(-> $out)?,)*
        }

        impl Api {
            fn load() -> Result<Self> {
                // SAFETY: le firme sono quelle delle intestazioni di PipeWire 0.3, che non cambiano.
                unsafe {
                    let library = Library::new("libpipewire-0.3.so.0").context(t!("manca PipeWire", "PipeWire is missing"))?;
                    let api = Self { $($field: *library.get($name)?,)* };
                    (*library.get::<unsafe extern "C" fn(*mut c_int, Thing)>(b"pw_init\0")?)(null_mut(), null_mut());
                    // Resta caricata finché Piuma è aperta.
                    std::mem::forget(library);
                    Ok(api)
                }
            }
        }
    };
}

library! {
    loop_new: b"pw_thread_loop_new\0" fn(*const c_char, Thing) -> Thing;
    loop_inside: b"pw_thread_loop_get_loop\0" fn(Thing) -> Thing;
    loop_start: b"pw_thread_loop_start\0" fn(Thing) -> c_int;
    loop_stop: b"pw_thread_loop_stop\0" fn(Thing);
    loop_destroy: b"pw_thread_loop_destroy\0" fn(Thing);
    context_new: b"pw_context_new\0" fn(Thing, Thing, usize) -> Thing;
    context_connect: b"pw_context_connect_fd\0" fn(Thing, c_int, Thing, usize) -> Thing;
    context_destroy: b"pw_context_destroy\0" fn(Thing);
    properties: b"pw_properties_new_string\0" fn(*const c_char) -> Thing;
    stream_new: b"pw_stream_new\0" fn(Thing, *const c_char, Thing) -> Thing;
    stream_listen: b"pw_stream_add_listener\0" fn(Thing, *mut [usize; 6], *const Events, Thing);
    stream_connect: b"pw_stream_connect\0" fn(Thing, c_int, u32, u32, *const *const u64, u32) -> c_int;
    stream_take: b"pw_stream_dequeue_buffer\0" fn(Thing) -> *mut Buffer;
    stream_give: b"pw_stream_queue_buffer\0" fn(Thing, *mut Buffer) -> c_int;
    stream_destroy: b"pw_stream_destroy\0" fn(Thing);
}

fn api() -> Result<&'static Api> {
    static API: OnceLock<Api> = OnceLock::new();
    if API.get().is_none() {
        let _ = API.set(Api::load()?);
    }
    API.get().context("PipeWire")
}

/// Ciò che serve alle chiamate di ritorno, tutte sul thread di PipeWire.
struct Watch {
    api: &'static Api,
    stream: Thing,
    size: (u32, u32),
    red_first: bool,
    show: Show,
    closed: AtomicBool,
}

unsafe extern "C" fn state_changed(watch: Thing, _old: c_int, new: c_int, error: *const c_char) {
    // SAFETY: `watch` è il nostro `Watch`, vivo finché c'è lo stream; il testo vale per la durata della chiamata.
    unsafe {
        if new <= 0 {
            if !error.is_null() {
                eprintln!("schermo: {}", CStr::from_ptr(error).to_string_lossy());
            }
            (*watch.cast::<Watch>()).closed.store(true, Ordering::Relaxed);
        }
    }
}

unsafe extern "C" fn param_changed(watch: Thing, id: u32, pod: *const u32) {
    if id != CHOSEN || pod.is_null() {
        return;
    }
    // SAFETY: il primo numero dice quanto è lungo il resto.
    unsafe {
        let words = std::slice::from_raw_parts(pod, 2 + *pod as usize / 4);
        if let Some((size, red_first)) = chosen(words) {
            let watch = &mut *watch.cast::<Watch>();
            (watch.size, watch.red_first) = (size, red_first);
        }
    }
}

unsafe extern "C" fn process(watch: Thing) {
    // SAFETY: i dati restano nostri finché non si restituiscono, e si leggono dentro i confini dichiarati.
    unsafe {
        let watch = &*watch.cast::<Watch>();
        let taken = (watch.api.stream_take)(watch.stream);
        if taken.is_null() {
            return;
        }
        let buffer = &*(*taken).buffer;
        if buffer.datas_count > 0 && watch.size.0 > 0 {
            let data = &*buffer.datas;
            if let (false, Some(chunk)) = (data.data.is_null(), data.chunk.as_ref()) {
                let start = chunk.offset.min(data.max_size) as usize;
                let bytes = std::slice::from_raw_parts(data.data.add(start), data.max_size as usize - start);
                let stride = (chunk.stride.unsigned_abs() as usize).max(watch.size.0 as usize * 4);
                // Un pezzo vuoto avvisa soltanto che si è mosso il puntatore.
                if chunk.size > 0 {
                    (watch.show)(watch.size, stride, bytes, watch.red_first);
                }
            }
        }
        (watch.api.stream_give)(watch.stream, taken);
    }
}

/// Misura e ordine dei colori del formato scelto.
fn chosen(words: &[u32]) -> Option<((u32, u32), bool)> {
    let [_, OBJECT, OBJECT_FORMAT, _, rest @ ..] = words else { return None };
    let (mut rest, mut size, mut format) = (rest, None, None);
    while let [key, _, length, kind, value @ ..] = rest {
        let long = *length as usize / 4;
        // Una scelta ristretta a un solo valore lo porta dopo le sue quattro parole.
        let inside = if *kind == CHOICE { value.get(4..long)? } else { value.get(..long)? };
        match (*key, inside) {
            (VIDEO_SIZE, [w, h, ..]) => size = Some((*w, *h)),
            (VIDEO_FORMAT, [id, ..]) => format = Some(*id),
            _ => {}
        }
        rest = value.get(long.next_multiple_of(2)..)?;
    }
    Some((size?, matches!(format?, RGBX | RGBA)))
}

/// I formati che Piuma sa leggere, in qualunque misura.
fn wanted(rate: u32) -> Vec<u64> {
    let mut words = vec![0, OBJECT, OBJECT_FORMAT, WANTED];
    let mut add = |key: u32, kind: u32, choice: Option<u32>, each: u32, values: &[u32]| {
        let long = values.len() as u32 * 4;
        words.extend([key, 0]);
        match choice {
            Some(choice) => words.extend([long + 16, CHOICE, choice, 0, each, kind]),
            None => words.extend([long, kind]),
        }
        words.extend(values);
        if words.len() % 2 == 1 {
            words.push(0);
        }
    };
    add(MEDIA_TYPE, ID, None, 4, &[2]);
    add(MEDIA_SUBTYPE, ID, None, 4, &[1]);
    add(VIDEO_FORMAT, ID, Some(ENUM), 4, &[BGRX, BGRX, BGRA, RGBX, RGBA]);
    add(VIDEO_SIZE, RECTANGLE, Some(RANGE), 8, &[1920, 1080, 1, 1, 8192, 8192]);
    add(VIDEO_RATE, FRACTION, Some(RANGE), 8, &[rate, 1, 0, 1, 240, 1]);
    words[0] = (words.len() as u32 - 2) * 4;
    // PipeWire vuole i dati allineati a otto byte.
    words.chunks_exact(2).map(|w| u64::from_ne_bytes([w[0].to_ne_bytes(), w[1].to_ne_bytes()].concat().try_into().unwrap_or_default())).collect()
}

/// Ciò che si è aperto, da chiudere in quest'ordine anche se qualcosa va storto a metà.
struct Opened {
    api: &'static Api,
    round: Thing,
    context: Thing,
    started: bool,
    watch: *mut Watch,
}

impl Drop for Opened {
    fn drop(&mut self) {
        // SAFETY: fermato il thread di PipeWire, nessuno usa più questi oggetti.
        unsafe {
            if self.started {
                (self.api.loop_stop)(self.round);
            }
            if !(*self.watch).stream.is_null() {
                (self.api.stream_destroy)((*self.watch).stream);
            }
            if !self.context.is_null() {
                // Chiude anche il collegamento.
                (self.api.context_destroy)(self.context);
            }
            if !self.round.is_null() {
                (self.api.loop_destroy)(self.round);
            }
            drop(Box::from_raw(self.watch));
        }
    }
}

/// Guarda quello che arriva da `node`, finché `over` non dice basta o il sistema non chiude.
pub fn watch(node: u32, fd: OwnedFd, rate: u32, show: Show, over: impl Fn() -> bool) -> Result<()> {
    let api = api()?;
    let watch = Box::into_raw(Box::new(Watch { api, stream: null_mut(), size: (0, 0), red_first: false, show, closed: AtomicBool::new(false) }));
    let mut opened = Opened { api, round: null_mut(), context: null_mut(), started: false, watch };
    // Collegato alla lista di PipeWire: deve stare fermo, e vivere più dello stream.
    let mut hook = Box::new([0usize; 6]);
    let format = wanted(rate);
    // SAFETY: ogni oggetto si controlla prima di usarlo; finché il thread non parte, qui si è soli.
    unsafe {
        opened.round = (api.loop_new)(c"piuma-schermo".as_ptr(), null_mut());
        ensure!(!opened.round.is_null(), "pw_thread_loop_new");
        opened.context = (api.context_new)((api.loop_inside)(opened.round), null_mut(), 0);
        ensure!(!opened.context.is_null(), "pw_context_new");
        let core = (api.context_connect)(opened.context, fd.into_raw_fd(), null_mut(), 0);
        ensure!(!core.is_null(), "pw_context_connect_fd");
        let about = (api.properties)(c"media.type=Video media.category=Capture media.role=Screen".as_ptr());
        (*watch).stream = (api.stream_new)(core, c"piuma-schermo".as_ptr(), about);
        ensure!(!(*watch).stream.is_null(), "pw_stream_new");
        (api.stream_listen)((*watch).stream, &raw mut *hook, &EVENTS, watch.cast());
        ensure!((api.stream_connect)((*watch).stream, 0, node, FLAGS, [format.as_ptr()].as_ptr(), 1) >= 0, "pw_stream_connect");
        ensure!((api.loop_start)(opened.round) >= 0, "pw_thread_loop_start");
        opened.started = true;
        while !over() && !(*watch).closed.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(200));
        }
    }
    drop(opened);
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    #[test]
    fn il_formato_si_scrive_e_si_legge() {
        let words: Vec<u32> = wanted(15).iter().flat_map(|w| w.to_ne_bytes().as_chunks::<4>().0.to_vec()).map(u32::from_ne_bytes).collect();
        assert_eq!(words[0] as usize, words.len() * 4 - 8);
        assert_eq!(chosen(&words), Some(((1920, 1080), false)));
        // Come risponde PipeWire: valori soli, senza scelte.
        let fixed = [64, OBJECT, OBJECT_FORMAT, CHOSEN, VIDEO_FORMAT, 0, 4, ID, RGBX, 0, VIDEO_SIZE, 0, 8, RECTANGLE, 800, 600];
        assert_eq!(chosen(&fixed), Some(((800, 600), true)));
        assert_eq!(chosen(&fixed[..10]), None);
    }

    /// Un video vero da PipeWire: serve `PIUMA_NODO`, il numero di chi lo manda.
    #[test]
    #[ignore = "serve PipeWire con un video in corso"]
    fn schermo_vero() {
        let node = std::env::var("PIUMA_NODO").unwrap().trim().parse().unwrap();
        let path = format!("{}/pipewire-0", std::env::var("XDG_RUNTIME_DIR").unwrap());
        let fd = OwnedFd::from(std::os::unix::net::UnixStream::connect(path).unwrap());
        let seen: Arc<Mutex<Vec<(u32, u32, usize, bool)>>> = Arc::default();
        let (add, count) = (seen.clone(), seen.clone());
        let show = Box::new(move |(w, h): (u32, u32), stride: usize, data: &[u8], _| add.lock().unwrap().push((w, h, stride, data.len() >= stride * h as usize && data.iter().any(|b| *b > 40))));
        let start = std::time::Instant::now();
        watch(node, fd, 15, show, move || count.lock().unwrap().len() >= 5 || start.elapsed() > Duration::from_secs(20)).unwrap();
        let seen = seen.lock().unwrap();
        println!("{seen:?}");
        assert!(seen.len() >= 5 && seen.iter().all(|s| (s.0, s.1, s.3) == (640, 360, true)), "{seen:?}");
    }
}
