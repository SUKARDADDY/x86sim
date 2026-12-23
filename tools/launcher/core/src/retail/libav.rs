//! The host's video decoders through the FFmpeg the system has (libavcodec, loaded at run time: x86Sim carries no
//! codec and needs none): NVDEC through CUDA on NVIDIA, VA-API on the others. Its bitstream parsing and reference
//! handling, with the pictures decoded by the GPU only: a stream the GPU does not take is refused, never decoded on
//! the CPU (the guest's own decoder does that).
use anyhow::{bail, ensure, Context, Result};
use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::ptr::{null, null_mut};

/// The functions used, of libavcodec and of the libavutil it brings
macro_rules! api {
    ($($name:ident($($arg:ty),*) $(-> $ret:ty)?;)*) => {
        struct Api { $($name: unsafe extern "C" fn($($arg),*) $(-> $ret)?,)* }
        impl Api {
            fn load(lib: *mut c_void) -> Option<Api> {
                Some(Api { $($name: {
                    // SAFETY: a function of FFmpeg's public API with this signature, by its name
                    let f = unsafe { libc::dlsym(lib, concat!(stringify!($name), "\0").as_ptr().cast()) };
                    if f.is_null() { return None; }
                    unsafe { std::mem::transmute::<*mut c_void, unsafe extern "C" fn($($arg),*) $(-> $ret)?>(f) }
                },)* })
            }
        }
    };
}
type Ptr = *mut c_void;
api! {
    avcodec_find_decoder_by_name(*const c_char) -> Ptr;
    avcodec_alloc_context3(Ptr) -> Ptr;
    avcodec_free_context(*mut Ptr);
    avcodec_open2(Ptr, Ptr, Ptr) -> c_int;
    avcodec_send_packet(Ptr, *const Packet) -> c_int;
    avcodec_receive_frame(Ptr, *mut Frame) -> c_int;
    av_packet_alloc() -> *mut Packet;
    av_packet_free(*mut *mut Packet);
    av_frame_alloc() -> *mut Frame;
    av_frame_free(*mut *mut Frame);
    av_frame_unref(*mut Frame);
    av_hwframe_transfer_data(*mut Frame, *const Frame, c_int) -> c_int;
    av_hwdevice_find_type_by_name(*const c_char) -> c_int;
    av_hwdevice_ctx_create(*mut Ptr, c_int, *const c_char, Ptr, c_int) -> c_int;
    av_buffer_create(*mut u8, usize, extern "C" fn(Ptr, *mut u8), Ptr, c_int) -> Ptr;
    av_buffer_ref(Ptr) -> Ptr;
    av_buffer_unref(*mut Ptr);
    av_get_pix_fmt(*const c_char) -> c_int;
    av_opt_set(Ptr, *const c_char, *const c_char, c_int) -> c_int;
    av_opt_get_int(Ptr, *const c_char, c_int, *mut i64) -> c_int;
    av_strerror(c_int, *mut c_char, usize) -> c_int;
}

/// AVPacket's first fields, the same in every release
#[repr(C)]
struct Packet {
    buf: Ptr,
    pts: i64,
    dts: i64,
    data: *const u8,
    size: c_int,
}

/// AVFrame's first fields, the same in every release
#[repr(C)]
struct Frame {
    data: [*mut u8; 8],
    linesize: [c_int; 8],
    extended_data: Ptr,
    width: c_int,
    height: c_int,
    nb_samples: c_int,
    format: c_int,
    _picture: [c_int; 4],
    pts: i64,
}

/// Where the fields that moved are, by libavcodec's major version (its ABI does not change within one): from the
/// headers of FFmpeg 4.4, 5.1, 6.1, 7.1, 8.0 and 9.1
struct Layout {
    major: u32,
    /// AVCodecContext
    get_format: usize,
    hw_device_ctx: usize,
    /// AVFrame.buf
    frame_buf: usize,
}
const LAYOUTS: [Layout; 6] = [
    Layout { major: 63, get_format: 192, hw_device_ctx: 560, frame_buf: 184 },
    Layout { major: 62, get_format: 192, hw_device_ctx: 560, frame_buf: 184 },
    Layout { major: 61, get_format: 192, hw_device_ctx: 560, frame_buf: 200 },
    Layout { major: 60, get_format: 152, hw_device_ctx: 864, frame_buf: 224 },
    Layout { major: 59, get_format: 152, hw_device_ctx: 872, frame_buf: 224 },
    Layout { major: 58, get_format: 152, hw_device_ctx: 1032, frame_buf: 288 },
];

const EAGAIN: c_int = -libc::EAGAIN;
/// AVERROR_EOF
const EOF: c_int = -i32::from_le_bytes(*b"EOF ");
const COLOR_RANGE_FULL: i64 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Codec {
    Avc,
    Hevc,
    Vp9,
    Av1,
}

/// libavcodec, and a GPU opened for it
pub struct Gpu {
    api: Api,
    layout: &'static Layout,
    device: Ptr,
    /// the pixel format of its decoded pictures
    format: c_int,
}
// SAFETY: a libavutil device context may be used by decoders on several threads
unsafe impl Send for Gpu {}
unsafe impl Sync for Gpu {}

impl Gpu {
    /// The GPU of this id ("<Vulkan's UUID>,<vendor>:<device>", crate::gpu::Gpu): NVIDIA's own decoder API, else VA-API
    /// on its render node
    pub fn open(id: &str) -> Result<Gpu> {
        let (uuid, pci) = id.split_once(',').context("a GPU's id")?;
        let (lib, layout) = LAYOUTS
            .iter()
            .find_map(|l| {
                let name = CString::new(format!("libavcodec.so.{}", l.major)).ok()?;
                // SAFETY: loading a system library
                let lib = unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
                (!lib.is_null()).then_some((lib, l))
            })
            .context("no libavcodec (FFmpeg 4.4 to 9)")?;
        let api = Api::load(lib).context("libavcodec lacks a function")?;
        let mut ways = vec![];
        if pci.starts_with("10de:") {
            // CUDA's UUIDs are Vulkan's; the only GPU it sees is its first
            std::env::set_var("CUDA_VISIBLE_DEVICES", format!("GPU-{uuid}"));
            ways.push((c"cuda", c"0".to_owned()));
        }
        if let Some(node) = render_node(pci) {
            ways.push((c"vaapi", node));
        }
        let mut last = None;
        for (kind, name) in ways {
            let mut device = null_mut();
            // SAFETY: NUL-terminated names; `device` is written on success
            unsafe {
                let r = (api.av_hwdevice_ctx_create)(&mut device, (api.av_hwdevice_find_type_by_name)(kind.as_ptr()), name.as_ptr(), null_mut(), 0);
                if r == 0 {
                    let format = (api.av_get_pix_fmt)(kind.as_ptr());
                    return Ok(Gpu { api, layout, device, format });
                }
                last = Some(format!("{kind:?}: {}", error(&api, r)));
            }
        }
        bail!("GPU {id}: {}", last.as_deref().unwrap_or("no render node"))
    }
}

impl Drop for Gpu {
    fn drop(&mut self) {
        // SAFETY: the reference made in open()
        unsafe { (self.api.av_buffer_unref)(&mut self.device) }
    }
}

/// The DRM render node of a GPU, by its vendor and device (of two alike, the first)
fn render_node(pci: &str) -> Option<CString> {
    let (vendor, device) = pci.split_once(':')?;
    let is = |dir: &std::path::Path, file: &str, want: &str| std::fs::read_to_string(dir.join("device").join(file)).is_ok_and(|v| v.trim().trim_start_matches("0x") == want);
    let mut nodes: Vec<_> = std::fs::read_dir("/sys/class/drm").ok()?.flatten().map(|e| e.path()).filter(|p| is(p, "vendor", vendor) && is(p, "device", device)).collect();
    nodes.sort();
    let name = nodes.iter().filter_map(|p| p.file_name()?.to_str()).find(|n| n.starts_with("renderD"))?;
    CString::new(format!("/dev/dri/{name}")).ok()
}

fn error(api: &Api, code: c_int) -> String {
    let mut b = [0 as c_char; 128];
    // SAFETY: writes a NUL-terminated string within the buffer
    unsafe {
        (api.av_strerror)(code, b.as_mut_ptr(), b.len());
        CStr::from_ptr(b.as_ptr()).to_string_lossy().into_owned()
    }
}

thread_local! {
    /// the pixel format choose_format takes: a decoder runs on its caller's thread ("threads" 1)
    static WANTED: std::cell::Cell<c_int> = const { std::cell::Cell::new(-1) };
}
/// The GPU's pictures or none
extern "C" fn choose_format(_: Ptr, mut offered: *const c_int) -> c_int {
    let want = WANTED.get();
    // SAFETY: libavcodec's list of formats ends with -1
    unsafe {
        while *offered != -1 {
            if *offered == want {
                return want;
            }
            offered = offered.add(1);
        }
    }
    -1
}
extern "C" fn keep(_: Ptr, _: *mut u8) {}

/// Two planes of a picture in memory: 8-bit NV12, or 10-bit P010
pub struct Planes {
    pub y: *mut u8,
    pub uv: *mut u8,
    /// bytes a row, in both
    pub pitch: usize,
    pub width: u32,
    pub height: u32,
    pub ten_bit: bool,
}

pub struct Decoder<'a> {
    gpu: &'a Gpu,
    ctx: Ptr,
    packet: *mut Packet,
    /// the last picture, and the one being received
    frames: [*mut Frame; 2],
    target: *mut Frame,
}

impl<'a> Decoder<'a> {
    pub fn new(gpu: &'a Gpu, codec: Codec) -> Result<Decoder<'a>> {
        let api = &gpu.api;
        // (by name: another library's software decoder may come first for AV1)
        let name = match codec {
            Codec::Avc => c"h264",
            Codec::Hevc => c"hevc",
            Codec::Vp9 => c"vp9",
            Codec::Av1 => c"av1",
        };
        // SAFETY: libavcodec's calls in their documented order; the two fields are where this version has them
        unsafe {
            let codec = (api.avcodec_find_decoder_by_name)(name.as_ptr());
            ensure!(!codec.is_null(), "this libavcodec has no {name:?} decoder");
            let ctx = (api.avcodec_alloc_context3)(codec);
            let frame = || (api.av_frame_alloc)();
            let d = Decoder { gpu, ctx, packet: (api.av_packet_alloc)(), frames: [frame(), frame()], target: frame() };
            ensure!(!ctx.is_null() && !d.packet.is_null() && !d.target.is_null() && d.frames.iter().all(|f| !f.is_null()), "out of memory");
            // a picture whose references are missing (after a seek) is shown as it is: the guest waits for each
            for (k, v) in [(c"threads", c"1"), (c"flags", c"+output_corrupt")] {
                (api.av_opt_set)(ctx, k.as_ptr(), v.as_ptr(), 0);
            }
            *ctx.byte_add(gpu.layout.get_format).cast() = choose_format as extern "C" fn(Ptr, *const c_int) -> c_int;
            *ctx.byte_add(gpu.layout.hw_device_ctx).cast() = (api.av_buffer_ref)(gpu.device);
            let r = (api.avcodec_open2)(ctx, codec, null_mut());
            ensure!(r == 0, "{name:?}: {}", error(api, r));
            Ok(d)
        }
    }
}

/// What a session needs of a decoder (video.rs; its tests have one of their own)
pub trait Pictures {
    /// One access unit, whose picture will carry `tag`; an empty one drains the decoder
    fn send(&mut self, unit: &[u8], tag: i64) -> Result<()>;
    /// The next picture that is ready, in display order: its tag
    fn receive(&mut self) -> Result<Option<i64>>;
    /// Copies the last picture received
    fn copy(&mut self, to: &Planes) -> Result<()>;
    /// Its samples use the full range
    fn full_range(&self) -> bool;
}

impl Pictures for Decoder<'_> {
    fn send(&mut self, unit: &[u8], tag: i64) -> Result<()> {
        WANTED.set(self.gpu.format);
        // SAFETY: the packet borrows `unit` for the call, which copies it
        let r = unsafe {
            (*self.packet).data = if unit.is_empty() { null() } else { unit.as_ptr() };
            (*self.packet).size = unit.len() as c_int;
            (*self.packet).pts = tag;
            (self.gpu.api.avcodec_send_packet)(self.ctx, self.packet)
        };
        ensure!(r == 0, "{}", error(&self.gpu.api, r));
        Ok(())
    }

    fn receive(&mut self) -> Result<Option<i64>> {
        // SAFETY: our own frame
        unsafe {
            let r = (self.gpu.api.avcodec_receive_frame)(self.ctx, self.frames[1]);
            if r == EAGAIN || r == EOF {
                return Ok(None);
            }
            ensure!(r == 0, "{}", error(&self.gpu.api, r));
            self.frames.swap(0, 1);
            Ok(Some((*self.frames[0]).pts))
        }
    }

    fn copy(&mut self, to: &Planes) -> Result<()> {
        let api = &self.gpu.api;
        // SAFETY: the caller's planes hold `height` and `height / 2` rows of `pitch` bytes; the target frame names
        // them only within this call
        unsafe {
            let (from, t) = (&*self.frames[0], &mut *self.target);
            ensure!(from.format == self.gpu.format, "no picture on the GPU");
            let size = (from.width, from.height);
            ensure!(size == (to.width as c_int, to.height as c_int), "a picture of {}x{}, not {}x{}", size.0, size.1, to.width, to.height);
            t.data[..2].copy_from_slice(&[to.y, to.uv]);
            t.linesize[..2].fill(to.pitch as c_int);
            (t.width, t.height) = size;
            t.format = (api.av_get_pix_fmt)(if to.ten_bit { c"p010le" } else { c"nv12" }.as_ptr());
            // a buffer of its own says that the target's planes are there already
            let buf = (&raw mut *t).byte_add(self.gpu.layout.frame_buf);
            *buf.cast() = (api.av_buffer_create)(to.y, to.pitch * to.height as usize, keep, null_mut(), 0);
            let r = (api.av_hwframe_transfer_data)(t, from, 0);
            (api.av_frame_unref)(t);
            ensure!(r == 0, "copying a picture: {}", error(api, r));
        }
        Ok(())
    }

    fn full_range(&self) -> bool {
        let mut v = 0;
        // SAFETY: an option of every decoder's context
        unsafe { (self.gpu.api.av_opt_get_int)(self.ctx, c"color_range".as_ptr(), 0, &mut v) };
        v == COLOR_RANGE_FULL
    }
}

impl Drop for Decoder<'_> {
    fn drop(&mut self) {
        let api = &self.gpu.api;
        // SAFETY: what new() made (each call takes null too)
        unsafe {
            for f in self.frames.iter_mut().chain([&mut self.target]) {
                (api.av_frame_free)(f);
            }
            (api.av_packet_free)(&mut self.packet);
            (api.avcodec_free_context)(&mut self.ctx);
        }
    }
}
