//! Rust lifetime boundary around the locally installed OnAir speech codec.
use super::{RATE, SAMPLES};
use libloading::Library;
use std::{ffi::c_void, path::Path, ptr::NonNull};

type Info = unsafe extern "C" fn() -> i32;
type Open = unsafe extern "C" fn() -> *mut c_void;
type Decode = unsafe extern "C" fn(*mut c_void, *const u8, usize, *mut i16, usize) -> i32;
type Close = unsafe extern "C" fn(*mut c_void);

pub(super) struct Codec {
    open: Open,
    decode: Decode,
    close: Close,
    _dll: Library,
}

pub(super) struct Decoder<'a> {
    codec: &'a Codec,
    state: NonNull<c_void>,
}

impl Codec {
    pub fn load(dll: &Path) -> Result<Self, String> {
        let path = dll.canonicalize().map_err(|e| {
            format!(
                "Не найден кодек Iridium: {} ({e}). Установите его в OnAir.",
                dll.display()
            )
        })?;
        // OnAir manages the plug-in and its notice. Never edit its preferences here.
        #[cfg(windows)]
        {
            let settings = std::env::var_os("APPDATA")
                .and_then(|dir| {
                    std::fs::read_to_string(Path::new(&dir).join("OnAir/settings.conf")).ok()
                })
                .unwrap_or_default();
            if !settings
                .trim_start_matches('\u{feff}')
                .lines()
                .any(|line| line.trim() == "codec_notice_iridium=1")
            {
                return Err(
                    "Откройте настройки OnAir и подтвердите уведомление для кодека Iridium.".into(),
                );
            }
        }
        // SAFETY: path must be the trusted OnAir Iridium plug-in. Restrict its
        // dependency search to the DLL's own directory and Windows System32.
        #[cfg(windows)]
        let library: Result<Library, _> = unsafe {
            libloading::os::windows::Library::load_with_flags(&path, 0x100 | 0x800).map(Into::into)
        };
        #[cfg(not(windows))]
        let library = unsafe { Library::new(&path) };
        let library = library.map_err(|e| format!("Не удалось открыть {}: {e}", path.display()))?;
        let symbol_error = |e| format!("Несовместимый кодек Iridium: {e}");
        // SAFETY: ABI v1 signatures. Copied symbols remain valid for the
        // lifetime of the Codec, and Decoder holds a borrow until close().
        unsafe {
            let abi = library
                .get::<Info>(b"onair_speech_abi\0")
                .map_err(symbol_error)?;
            if abi() != 1 {
                return Err("Для кодека Iridium нужен OnAir Speech ABI 1".into());
            }
            let rate = library
                .get::<Info>(b"onair_speech_sample_rate\0")
                .map_err(symbol_error)?;
            if rate() != RATE as i32 {
                return Err("Требуется кодек Iridium с частотой звука 8000 Гц".into());
            }
            let open = *library
                .get::<Open>(b"onair_speech_open\0")
                .map_err(symbol_error)?;
            let decode = *library
                .get::<Decode>(b"onair_speech_decode\0")
                .map_err(symbol_error)?;
            let close = *library
                .get::<Close>(b"onair_speech_close\0")
                .map_err(symbol_error)?;
            Ok(Self {
                open,
                decode,
                close,
                _dll: library,
            })
        }
    }

    pub fn open(&self) -> Result<Decoder<'_>, String> {
        // SAFETY: owner keeps the DLL loaded, Drop below closes the state once.
        let ptr = unsafe { (self.open)() };
        let state = NonNull::new(ptr).ok_or("Кодек Iridium не создал декодер")?;
        Ok(Decoder { codec: self, state })
    }
}

impl Decoder<'_> {
    pub fn decode(&mut self, data: &[u8; 39]) -> Result<Option<[i16; SAMPLES]>, String> {
        let mut out = [0i16; 2048];
        // SAFETY: state is live, exclusive, and called with valid input and PCM
        // buffers. Output size is expressed in 16-bit samples, not bytes.
        let n = unsafe {
            (self.codec.decode)(
                self.state.as_ptr(),
                data.as_ptr(),
                data.len(),
                out.as_mut_ptr(),
                out.len(),
            )
        };
        if n <= 0 {
            return Ok(None);
        }
        if n as usize != SAMPLES {
            return Err(format!(
                "Кодек вернул {n} отсчётов вместо {SAMPLES} за 90 мс"
            ));
        }
        let mut pcm = [0; SAMPLES];
        pcm.copy_from_slice(&out[..SAMPLES]);
        Ok(Some(pcm))
    }
}

impl Drop for Decoder<'_> {
    fn drop(&mut self) {
        // SAFETY: Decoder owns a single successful open() and cannot be cloned.
        unsafe { (self.codec.close)(self.state.as_ptr()) };
    }
}
