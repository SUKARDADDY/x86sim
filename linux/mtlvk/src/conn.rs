//! One metalhostd connection: object table and the VKMTL request handlers.
use crate::hidden::{Paint, Window};
use crate::proto::*;
use metal2vulkan::bind::SamplerDescriptor;
use metal2vulkan::library::{FunctionConstantValue, FunctionConstantValues, FunctionStage, Library};
use metal2vulkan::metal::state::{DepthStencilDescriptor, StencilDescriptor};
use metal2vulkan::metal::{
    AttributeFormat, BlendFactor, BlendOperation, ColorWriteMask, CompareFunction, CullMode, DataType, DepthClipMode, IndexType, PixelFormat, PrimitiveTopologyClass, PrimitiveType,
    SamplerAddressMode, SamplerBorderColor, SamplerMinMagFilter, SamplerMipFilter, StencilOperation, StepFunction, TextureSwizzle, TextureSwizzleChannels, TextureType, TextureUsage, TriangleFillMode,
    VertexFormat, VertexStepFunction, Winding,
};
use metal2vulkan::pipeline::{
    ColorAttachmentDescriptor, FunctionDescriptor, RenderPipelineDescriptor, StageInputAttributeDescriptor, StageInputDescriptor, StageInputLayoutDescriptor, VertexAttributeDescriptor,
    VertexBufferLayoutDescriptor, VertexDescriptor,
};
use metal2vulkan::pipeline::{ComputePipelineDescriptor, StageSource};
use metal2vulkan::reflection::OpaqueShape;
use metal2vulkan_runtime::{
    BlitCommandEncoder, Buffer, BufferLayout, ClearColor, CommandBuffer, CommandBufferStatus, CommandQueue, ComputeCommandEncoder, ComputePipelineState, DepthStencilState, Device, DispatchType,
    HostBytes, IndexBuffer, IndexClass, LoadAction, MemoryClass, NumberedSampler, Region, RenderCommandEncoder, RenderPassDescriptor, RenderPipelineState, Resource, ResourceUsage, SamplerState,
    ScissorRect, SharedEvent, StorageMode, StoreAction, Texture, TextureDescriptor, TexturePlace, Viewport,
};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;
use std::ptr::NonNull;
use std::sync::{Arc, Mutex};

type Res<T> = Result<T, String>;

/// x86Sim: VKMTL_CPS_NEW's trailing stage input descriptor (MTLComputePipelineDescriptor.stageInputDescriptor):
/// {u32 has, u32 indexType, u32 indexBufferIndex, u32 nlayouts, u32 nattrs, u32 pad, nlayouts x vkmtl_vlayout,
///  nattrs x vkmtl_vattr}; a layout's stride ~0 is MTLBufferLayoutStrideDynamic.
fn stage_input_desc(r: &mut Rd) -> Res<Option<StageInputDescriptor>> {
    let (has, index_type, index_buffer, nl, na, _) = (r.u32(), r.u32(), r.u32(), r.u32(), r.u32(), r.u32());
    let mut d = StageInputDescriptor::new();
    d.index_type = IndexType::try_from(index_type).map_err(err("stage input index type"))?;
    d.index_buffer_index = index_buffer;
    for _ in 0..nl {
        let (index, stride, step, rate) = (r.u32(), r.u32(), r.u32(), r.u32());
        let mut l = StageInputLayoutDescriptor::new(if stride == u32::MAX { None } else { Some(stride) });
        l.step_function = StepFunction::try_from(step).map_err(err("stage input step function"))?;
        l.step_rate = rate;
        d.layouts.insert(index, l);
    }
    for _ in 0..na {
        let (index, format, offset, bi) = (r.u32(), r.u32(), r.u32(), r.u32());
        let f = AttributeFormat::try_from(format).map_err(err("stage input attribute format"))?;
        d.attributes.insert(index, StageInputAttributeDescriptor::new(f, offset, bi));
    }
    if r.short {
        return Err("truncated CPS_NEW stage input".into());
    }
    Ok(if has != 0 { Some(d) } else { None })
}

fn err<E: std::fmt::Display>(what: &str) -> impl FnOnce(E) -> String + '_ {
    move |e| format!("{what}: {e}")
}

/// The new runtime places every texture and sampler state at an index of set 1 that the consumer chooses from its
/// grants (Set 1 and index grants in metal2vulkan-runtime's README); one device serves every connection, so the
/// indices are the process's. A released index is handed out again only after REUSE_DELAY: the runtime leaves a
/// placement at an index that work committed before its release still reads undefined, and nothing here tracks a
/// release's command buffers, so the delay stands in for their retirement. Constexpr samplers keep the index their
/// state words took first, for good (few distinct ones), as the conformance suite's consumer does.
struct IndexPool {
    /// the class's range
    start: u32,
    /// next never-used index of the class's range
    fresh: u32,
    end: u32,
    /// released indices with their release time, oldest first
    released: VecDeque<(u32, std::time::Instant)>,
}

const REUSE_DELAY: std::time::Duration = std::time::Duration::from_secs(5);

impl IndexPool {
    fn new(class: IndexClass) -> IndexPool {
        let r = class.range();
        IndexPool { start: r.start, fresh: r.start, end: r.end, released: VecDeque::new() }
    }
    /// (indices held, released ones waiting out REUSE_DELAY counted as free; the class's indices)
    fn usage(&self) -> (u32, u32) {
        (self.fresh - self.start - self.released.len() as u32, self.end - self.start)
    }
    fn take(&mut self) -> Option<u32> {
        if self.released.front().is_some_and(|(_, t)| t.elapsed() >= REUSE_DELAY) {
            return self.released.pop_front().map(|(i, _)| i);
        }
        if self.fresh < self.end {
            self.fresh += 1;
            return Some(self.fresh - 1);
        }
        // every index is live or released moments ago: take the oldest release
        self.released.pop_front().map(|(i, _)| i)
    }
}

struct Indices {
    texture: IndexPool,
    sampler: IndexPool,
    constexprs: HashMap<[u64; 2], u32>,
}

static INDICES: std::sync::LazyLock<Mutex<Indices>> =
    std::sync::LazyLock::new(|| Mutex::new(Indices { texture: IndexPool::new(IndexClass::Texture), sampler: IndexPool::new(IndexClass::Sampler), constexprs: HashMap::new() }));

impl Indices {
    fn pool(&mut self, class: IndexClass) -> &mut IndexPool {
        if class == IndexClass::Texture {
            &mut self.texture
        } else {
            &mut self.sampler
        }
    }
}

fn indices() -> std::sync::MutexGuard<'static, Indices> {
    INDICES.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Grants the device both classes' whole ranges, once, before any texture or sampler is made.
pub fn grant_indices(device: &Device) -> Res<()> {
    for class in [IndexClass::Texture, IndexClass::Sampler] {
        let r = class.range();
        // the grant lasts as long as the device; nothing needs its handle
        let _: metal2vulkan_runtime::IndexGrant = device.grant_indices(class, r.start, r.end - r.start).map_err(err("grant_indices"))?;
    }
    Ok(())
}

fn take_index(class: IndexClass) -> Res<u32> {
    indices().pool(class).take().ok_or_else(|| format!("no free {class:?} index"))
}

fn release_index(class: IndexClass, index: u32) {
    indices().pool(class).released.push_back((index, std::time::Instant::now()));
}

/// x86Sim (issue #295): a sampler state's descriptor as metalhostd sends it (vkmtl_samplerdesc's first 13 words:
/// filters, address modes, border colour, normalized, the LOD clamps' bits, lodAverage, maxAnisotropy, compare).
/// Everything of a sampler state the GPU sees is in it: its label and supportArgumentBuffers stay in metalhostd.
type SamplerKey = [u32; 13];

/// x86Sim (issue #295): sampler states are shared by descriptor across every connection. Each state used to take an
/// index of the sampler arrays of its own (3,999 for the whole process, `IndexClass::Sampler`), and every phone's
/// SpringBoard, UI services and apps make the same few dozen descriptors over and over: at ~31 phones on one mtlvk the
/// indices ran out ("no free Sampler index") and apps aborted ("unable to allocate sampler state"). A state of an
/// equal descriptor is now the same runtime state, at the same index with the same gpuResourceID, which is what the
/// GPU reads of it either way; its LOD-clamp variants are a cache of the state's. The state and its index go once
/// the last Metal sampler object of its descriptor is deleted or its connection ends.
struct SharedSampler {
    state: SamplerState,
    index: u32,
    /// the Metal sampler objects of every connection holding it
    holders: u32,
}

static SAMPLERS: std::sync::LazyLock<Mutex<HashMap<SamplerKey, SharedSampler>>> = std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));

fn shared_samplers() -> std::sync::MutexGuard<'static, HashMap<SamplerKey, SharedSampler>> {
    SAMPLERS.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The shared state of `key` for one more Metal sampler object, made by `make` at a new index where none lives.
fn take_sampler(key: SamplerKey, make: impl FnOnce(u32) -> Result<SamplerState, String>) -> Res<SamplerState> {
    let mut all = shared_samplers();
    if let Some(s) = all.get_mut(&key) {
        s.holders += 1;
        return Ok(s.state.clone());
    }
    let index = take_index(IndexClass::Sampler)?;
    match make(index) {
        Ok(state) => {
            all.insert(key, SharedSampler { state: state.clone(), index, holders: 1 });
            Ok(state)
        }
        Err(e) => {
            drop(all);
            release_index(IndexClass::Sampler, index);
            Err(e)
        }
    }
}

/// One Metal sampler object of `key` fewer: the last one's going drops the state and gives its index back.
fn give_sampler(key: &SamplerKey) {
    let gone = {
        let mut all = shared_samplers();
        let Some(s) = all.get_mut(key) else { return };
        s.holders -= 1;
        if s.holders > 0 {
            return;
        }
        all.remove(key)
    };
    if let Some(s) = gone {
        let index = s.index;
        // the runtime's release of the state (and its device samplers) runs outside the table's lock
        drop(s);
        release_index(IndexClass::Sampler, index);
        crate::bufstate::indices(false);
    }
}

/// x86Sim (issue #295): the set-1 indices in use, for mtlvk.log's connect/close lines and `<socket>.state`
/// (`x86sim limits`).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct IndexUse {
    /// sampler indices held (shared sampler states and constexpr samplers) / the class's indices
    pub sampler_used: u32,
    pub sampler_max: u32,
    /// Metal sampler objects alive on every connection, and the distinct states they share
    pub sampler_objects: u32,
    pub sampler_states: u32,
    pub texture_used: u32,
    pub texture_max: u32,
}

pub fn index_use() -> IndexUse {
    let (sampler_objects, sampler_states) = {
        let all = shared_samplers();
        (all.values().map(|s| s.holders).sum(), all.len() as u32)
    };
    let i = indices();
    let ((sampler_used, sampler_max), (texture_used, texture_max)) = (i.sampler.usage(), i.texture.usage());
    IndexUse { sampler_used, sampler_max, sampler_objects, sampler_states, texture_used, texture_max }
}

impl std::fmt::Display for IndexUse {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(
            f,
            "sampler indices {}/{} ({} sampler objects share {} states), texture indices {}/{}",
            self.sampler_used, self.sampler_max, self.sampler_objects, self.sampler_states, self.texture_used, self.texture_max
        )
    }
}

/// A pipeline's numbered samplers: a constexpr sampler takes the index its state words took first; a texture read's
/// or write's sampler takes nothing at its index (0).
fn sampler_ids(samplers: &[NumberedSampler]) -> Result<Vec<u32>, metal2vulkan_runtime::Error> {
    let mut i = indices();
    let mut out = Vec::with_capacity(samplers.len());
    for s in samplers {
        out.push(match s {
            NumberedSampler::Constexpr(words) => match i.constexprs.get(words) {
                Some(&x) => x,
                None => {
                    // an exhausted pool answers 0: the runtime refuses the state rather than share an index
                    let x = i.sampler.take().unwrap_or(0);
                    i.constexprs.insert(*words, x);
                    x
                }
            },
            _ => 0,
        });
    }
    Ok(out)
}

/// The index a texture of `pf` and `usage` takes: where shaders reach it (shader read or write, no usage bit,
/// which is every usage, or a colour render target, which a fragment function reads through its attachment).
fn texture_reached(pf: PixelFormat, usage: TextureUsage) -> bool {
    let reached = TextureUsage::SHADER_READ | TextureUsage::SHADER_WRITE;
    let color_target = usage.contains(TextureUsage::RENDER_TARGET) && !metal2vulkan::metal::format::is_depth_stencil(pf);
    usage.is_empty() || usage.intersects(reached) || color_target
}

/// MTLTextureSwizzleChannels as metalhostd packs it (vk_swizzle_bits): red's source in the low byte, then green's,
/// blue's and alpha's.
fn swizzle_channels(bits: u32) -> Res<TextureSwizzleChannels> {
    let c = |b: u32| TextureSwizzle::try_from((bits >> b) & 0xff).map_err(err("swizzle"));
    Ok(TextureSwizzleChannels::new(c(0)?, c(8)?, c(16)?, c(24)?))
}

fn origin3(x: u64, y: u64, z: u64) -> [u32; 3] {
    [x as u32, y as u32, z as u32]
}

fn load_action(raw: u32) -> Res<LoadAction> {
    Ok(match raw {
        0 => LoadAction::DontCare,
        1 => LoadAction::Load,
        2 => LoadAction::Clear,
        _ => return Err(format!("load action {raw}")),
    })
}

fn store_action(raw: u32) -> Res<StoreAction> {
    Ok(match raw {
        0 => StoreAction::DontCare,
        1 => StoreAction::Store,
        2 => StoreAction::MultisampleResolve,
        3 => StoreAction::StoreAndMultisampleResolve,
        4 => StoreAction::Unknown,
        5 => StoreAction::CustomSampleDepthStore,
        _ => return Err(format!("store action {raw}")),
    })
}

fn viewport(c: &mut Rd) -> Viewport {
    Viewport { origin_x: c.f64(), origin_y: c.f64(), width: c.f64(), height: c.f64(), znear: c.f64(), zfar: c.f64() }
}

/// MTLResourceUsage bits (read 1, write 2, sample 4) as the runtime's.
fn resource_usage(bits: u32) -> ResourceUsage {
    let mut u = ResourceUsage::READ;
    if bits & 2 != 0 {
        u = if bits & 1 != 0 { u | ResourceUsage::WRITE } else { ResourceUsage::WRITE };
    }
    if bits & 4 != 0 {
        u = u | ResourceUsage::SAMPLE;
    }
    u
}

fn place(slice: u64, level: u64, origin: [u32; 3]) -> TexturePlace {
    TexturePlace { slice: slice as u32, level: level as u32, origin }
}

/// Whether `device` is an integrated GPU whose driver is Dozen (WSL 2: Vulkan on the host's Direct3D 12).
fn on_integrated_dozen(device: &Device) -> bool {
    let raw = device.raw();
    let mut driver = ash::vk::PhysicalDeviceDriverProperties::default();
    let mut props = ash::vk::PhysicalDeviceProperties2::default().push_next(&mut driver);
    // SAFETY: a query of the device's own physical device (Vulkan 1.2 is in the runtime's floor).
    unsafe { raw.instance.get_physical_device_properties2(raw.physical_device, &mut props) };
    let integrated = props.properties.device_type == ash::vk::PhysicalDeviceType::INTEGRATED_GPU;
    driver.driver_id == ash::vk::DriverId::MESA_DOZEN && integrated
}

/// The device's name and the `registryID` mtlvk answers for it: Vulkan's vendor and device ids (the old runtime's
/// `Device::name` / `registry_id`, which the new one does not keep).
pub fn device_identity(device: &Device) -> (String, u64) {
    let raw = device.raw();
    // SAFETY: a query of the device's own physical device.
    let p = unsafe { raw.instance.get_physical_device_properties(raw.physical_device) };
    let name = p.device_name_as_c_str().map(|c| c.to_string_lossy().into_owned()).unwrap_or_default();
    (name, ((p.vendor_id as u64) << 32) | p.device_id as u64)
}

/// MTLFunctionType of a library function's stage (0 where Metal names none).
fn function_type(stage: FunctionStage) -> u32 {
    match stage {
        FunctionStage::Vertex => 1,
        FunctionStage::Fragment => 2,
        FunctionStage::Kernel => 3,
        FunctionStage::Extern => 4,
        FunctionStage::Visible => 5,
        FunctionStage::Intersection => 6,
        FunctionStage::Mesh => 7,
        FunctionStage::Object => 8,
        _ => 0,
    }
}

/// A shared buffer of `len` bytes the runtime places in a block of its own (the block goes back with the buffer).
fn own_buffer(device: &Device, len: u64) -> Res<Buffer> {
    let block = device.take_block(MemoryClass::Shared, len.max(1)).map_err(err("take_block"))?;
    device.new_buffer(block.id, 0, len.max(1), Some(0)).map_err(err("new_buffer"))
}

/// A MAP_SHARED mapping of a memfd from metalhostd.
struct Mapping {
    base: *mut u8,
    len: usize,
}
// SAFETY: plain shared memory; the GPU and both processes access it under Metal's rules.
unsafe impl Send for Mapping {}
unsafe impl Sync for Mapping {}
thread_local! {
    // x86Sim debug: the color attachment ids of the render pass last decoded (MTLVK_DUMP_IDS)
    static LAST_PASS_IDS: RefCell<Vec<u64>> = const { RefCell::new(Vec::new()) };
    // x86Sim debug: MTLVK_DUMP_SAMPLED_BY=<fragment function>: the textures its draws sample are dumped with the pass
    static PIPE_NAMES: RefCell<HashMap<u64, String>> = RefCell::new(HashMap::new());
    static SAMPLED_MATCH: Cell<bool> = const { Cell::new(false) };
    static SKIP_PASS: Cell<bool> = const { Cell::new(false) };
    static CUR_PSO: RefCell<String> = const { RefCell::new(String::new()) };
    static SKIP_PASS_RESOLVES: Cell<bool> = const { Cell::new(false) };
    static BOUND: RefCell<HashMap<(u32, u32), (u64, u64)>> = RefCell::new(HashMap::new());
    static SAMPLED: RefCell<Vec<(Texture, u64)>> = const { RefCell::new(Vec::new()) };
}
static DUMP_T0: std::sync::LazyLock<std::time::Instant> = std::sync::LazyLock::new(std::time::Instant::now);

/// x86Sim debug knobs, read once (several are looked at for every command).
struct Knobs {
    /// MTLVK_LOG_PASSES: every pass, binding and draw on stderr
    log_passes: bool,
    /// MTLVK_DUMP_PASSES=<dir>
    dump_dir: Option<String>,
    /// MTLVK_DUMP_IDS=<hex ids,...>: only passes rendering into one of these textures
    dump_ids: Option<Vec<u64>>,
    /// MTLVK_DUMP_RESOLVES: only passes with a resolve texture
    dump_resolves: bool,
    /// MTLVK_DUMP_PASSES without MTLVK_DUMP_IDS or MTLVK_DUMP_RESOLVES: compute encoders are dumped too
    dump_compute: bool,
    /// MTLVK_DUMP_AFTER=<seconds since mtlvk started> before the pass dump starts
    dump_after: Option<f64>,
    /// MTLVK_DUMP_MAX: command buffers with render passes dumped (default 60)
    dump_max: u32,
    dump_sampled_by: Option<String>,
    /// MTLVK_DUMP_REPLACE=<dir>: every replaceRegion's bytes
    dump_replace: Option<std::ffi::OsString>,
    skip_resolve_draws: bool,
    skip_frag: Option<String>,
    skip_pso: Option<String>,
    draw_stats: bool,
    occlusion_hack: bool,
}

static KNOBS: std::sync::LazyLock<Knobs> = std::sync::LazyLock::new(|| {
    let var = |k: &str| std::env::var(k).ok();
    let set = |k: &str| std::env::var_os(k).is_some();
    let dump_dir = var("MTLVK_DUMP_PASSES");
    Knobs {
        log_passes: set("MTLVK_LOG_PASSES"),
        dump_compute: dump_dir.is_some() && !set("MTLVK_DUMP_IDS") && !set("MTLVK_DUMP_RESOLVES"),
        dump_dir,
        dump_ids: var("MTLVK_DUMP_IDS").map(|l| l.split(',').filter_map(|x| u64::from_str_radix(x.trim().trim_start_matches("0x"), 16).ok()).collect()),
        dump_resolves: set("MTLVK_DUMP_RESOLVES"),
        dump_after: var("MTLVK_DUMP_AFTER").and_then(|v| v.parse().ok()),
        dump_max: var("MTLVK_DUMP_MAX").and_then(|v| v.parse().ok()).unwrap_or(60),
        dump_sampled_by: var("MTLVK_DUMP_SAMPLED_BY"),
        dump_replace: std::env::var_os("MTLVK_DUMP_REPLACE"),
        skip_resolve_draws: set("MTLVK_SKIP_RESOLVE_DRAWS"),
        skip_frag: var("MTLVK_SKIP_FRAG"),
        skip_pso: var("MTLVK_SKIP_PSO"),
        draw_stats: set("MTLVK_DRAW_STATS"),
        occlusion_hack: set("MTLVK_OCCLUSION_HACK"),
    }
});

impl Knobs {
    /// MTLVK_DUMP_AFTER has passed (or is unset)
    fn dump_started(&self) -> bool {
        self.dump_after.is_none_or(|after| DUMP_T0.elapsed().as_secs_f64() >= after)
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        // SAFETY: our own mapping, unmapped once.
        unsafe { libc::munmap(self.base.cast(), self.len) };
    }
}

/// A buffer whose pages could not be imported: the runtime owns the GPU copy, and the shared mapping
/// is synchronised with it around each command buffer (copy before commit, back after completion).
#[derive(Clone)]
struct Mirror {
    buffer: Buffer,
    /// keeps `ptr..ptr + len` mapped
    _map: Arc<Mapping>,
    ptr: usize,
    len: usize,
    /// x86Sim: what the GPU's copy holds of the host's bytes, as `to_gpu` gave them or `to_host` brought them back
    /// (MTLVK_MIRROR_CHANGED): `to_host` keeps the words where the GPU's copy differs from it, `to_gpu` stores those
    /// where the host's do. Empty until the first `to_gpu`.
    sent: Arc<std::sync::Mutex<Vec<u8>>>,
}

/// x86Sim: the unit `Mirror::to_host` compares (a cache line); in one that changed, the 4-byte words that did are stored.
const MIRROR_CHUNK: usize = 64;

impl Mirror {
    fn to_gpu(&self) {
        let Some(c) = self.buffer.contents() else { return };
        if !*MIRROR_CHANGED {
            // SAFETY: both ranges are `len` bytes of live mappings.
            unsafe { std::ptr::copy_nonoverlapping(self.ptr as *const u8, c.as_ptr(), self.len) };
            return;
        }
        // The host pages are shared with guest processes that may write them while this runs: they are read once,
        // into `sent`, and the GPU gets that same copy, so the two agree byte for byte.
        let mut sent = self.sent.lock().unwrap_or_else(|e| e.into_inner());
        if sent.len() == self.len {
            // x86Sim (#733): after the first copy only the words the guest's CPU changed since the last one go to the
            // GPU. A whole copy put the host's bytes back over what an earlier command buffer, still running or not
            // yet copied back, had written into the GPU's copy: Core Image writes a 4:2:0 surface's two planes in two
            // command buffers, and the first plane came back as it was before (Vision's optical flow, text and
            // rectangles saw blank images on Dozen, where every shared buffer is a mirror).
            let gpu = c.as_ptr() as usize;
            let parts = if self.len >= MIRROR_PAR_MIN { *MIRROR_THREADS } else { 1 };
            let per = self.len.div_ceil(parts).next_multiple_of(MIRROR_CHUNK);
            std::thread::scope(|sc| {
                for (k, s) in sent.chunks_mut(per).enumerate() {
                    let (host, gpu) = (self.ptr + k * per, gpu + k * per);
                    if parts <= 1 {
                        to_gpu_range(host, s, gpu);
                    } else {
                        sc.spawn(move || to_gpu_range(host, s, gpu));
                    }
                }
            });
            return;
        }
        sent.resize(self.len, 0);
        // In blocks that stay in the cache, so the second copy reads `sent` from there and not from memory.
        const BLOCK: usize = 64 << 10;
        let mut at = 0;
        while at < self.len {
            let n = BLOCK.min(self.len - at);
            // SAFETY: `at..at + n` lies inside the host mapping, `sent` and the GPU buffer, each `len` bytes.
            unsafe {
                std::ptr::copy_nonoverlapping((self.ptr as *const u8).add(at), sent.as_mut_ptr().add(at), n);
                std::ptr::copy_nonoverlapping(sent.as_ptr().add(at), c.as_ptr().add(at), n);
            }
            at += n;
        }
    }
    /// Copies the GPU's copy back to the host pages. x86Sim: only the chunks the GPU changed since `to_gpu`. A
    /// whole copy put back every byte as it was at `to_gpu`, over whatever a guest process wrote to the pages while
    /// the command buffer ran: with an older metalhostd (every mirror copied around every command buffer) a surface
    /// the CPU was filling (the wallpaper, an icon) lost those writes and showed black or nothing.
    fn to_host(&self) {
        let Some(c) = self.buffer.contents() else { return };
        let sent = if *MIRROR_CHANGED { Some(self.sent.lock().unwrap_or_else(|e| e.into_inner())) } else { None };
        let Some(mut sent) = sent.filter(|s| s.len() == self.len) else {
            // SAFETY: both ranges are `len` bytes of live mappings.
            unsafe { std::ptr::copy_nonoverlapping(c.as_ptr(), self.ptr as *mut u8, self.len) };
            return;
        };
        // SAFETY: the GPU buffer's `len` bytes; the host pages are written only through raw stores below.
        let gpu = unsafe { std::slice::from_raw_parts(c.as_ptr() as *const u8, self.len) };
        // x86Sim: on this thread alone. An iPhone's screen comes through here at every frame, 12.7 MB, and the work is
        // bound by memory: it takes 1.9 ms of processor time, where four threads going word by word took 4.7 and were
        // 0.1 ms sooner done.
        to_host_range(gpu, &mut sent, self.ptr);
    }
}

/// x86Sim: mirrors of at least this many bytes are looked through on several threads before a command buffer
/// (`MTLVK_MIRROR_THREADS`, default 4)
const MIRROR_PAR_MIN: usize = 2 << 20;
static MIRROR_THREADS: std::sync::LazyLock<usize> = std::sync::LazyLock::new(|| {
    std::env::var("MTLVK_MIRROR_THREADS").ok().and_then(|v| v.parse().ok()).unwrap_or(4).clamp(1, 16)
});

/// `Mirror::to_gpu` after its first copy, for one range: `host` the bytes' address in the host mapping, `sent` the
/// snapshot of what the GPU's copy holds (as given, or as copied back), `gpu` their address in the GPU's copy. Each
/// chunk of host bytes is read once; the 4-byte words that differ from the snapshot are stored in both, the others
/// left as the GPU's copy has them.
fn to_gpu_range(host: usize, sent: &mut [u8], gpu: usize) {
    let (host, gpu) = (host as *const u8, gpu as *mut u8);
    let mut chunk = [0u8; MIRROR_CHUNK];
    let mut at = 0;
    while at < sent.len() {
        let end = (at + MIRROR_CHUNK).min(sent.len());
        let h = &mut chunk[..end - at];
        // SAFETY: `at..end` lies inside this range of the host mapping.
        unsafe { std::ptr::copy_nonoverlapping(host.add(at), h.as_mut_ptr(), h.len()) };
        let s = &mut sent[at..end];
        if *h != *s {
            let mut i = 0;
            while i + 4 <= h.len() {
                if h[i..i + 4] != s[i..i + 4] {
                    // SAFETY: `at + i..at + i + 4` lies inside this range of the GPU's copy.
                    unsafe { std::ptr::copy_nonoverlapping(h.as_ptr().add(i), gpu.add(at + i), 4) };
                }
                i += 4;
            }
            for j in i..h.len() {
                if h[j] != s[j] {
                    // SAFETY: `at + j` lies inside this range of the GPU's copy.
                    unsafe { *gpu.add(at + j) = h[j] };
                }
            }
            s.copy_from_slice(h);
        }
        at = end;
    }
}

/// `Mirror::to_host` for one range: `gpu` the GPU's copy, `sent` the snapshot of the same bytes, `host` their address
/// in the host mapping. Only the chunks that changed, and within them only the changed 4-byte words, are stored.
fn to_host_range(gpu: &[u8], sent: &mut [u8], host: usize) {
    let whole = if is_x86_feature_detected!("avx2") { gpu.len() & !(MIRROR_CHUNK - 1) } else { 0 };
    // SAFETY: the CPU has AVX2, or `whole` is 0; the three ranges are at least `whole` bytes long.
    unsafe { to_host_avx2(&gpu[..whole], &mut sent[..whole], host) };
    to_host_words(&gpu[whole..], &mut sent[whole..], host + whole);
}

/// `to_host_range` for whole chunks: a masked store writes the words that changed and leaves the others' memory alone.
#[target_feature(enable = "avx2")]
unsafe fn to_host_avx2(gpu: &[u8], sent: &mut [u8], host: usize) {
    use std::arch::x86_64::*;
    let (gpu, sent, host, len) = (gpu.as_ptr(), sent.as_mut_ptr(), host as *mut u8, gpu.len());
    let ones = _mm256_set1_epi32(-1);
    for at in (0..len).step_by(MIRROR_CHUNK) {
        // SAFETY: `at..at + MIRROR_CHUNK` lies inside all three ranges; unaligned loads and stores.
        unsafe {
            let halves = [at, at + 32].map(|p| {
                let g = _mm256_loadu_si256(gpu.add(p).cast());
                (p, g, _mm256_cmpeq_epi32(g, _mm256_loadu_si256(sent.add(p).cast())))
            });
            if _mm256_movemask_epi8(_mm256_and_si256(halves[0].2, halves[1].2)) != -1 {
                for (p, g, same) in halves {
                    _mm256_maskstore_epi32(host.add(p).cast(), _mm256_xor_si256(same, ones), g);
                    _mm256_storeu_si256(sent.add(p).cast(), g);
                }
            }
        }
    }
}

fn to_host_words(gpu: &[u8], sent: &mut [u8], host: usize) {
    let host = host as *mut u8;
    let mut at = 0;
    while at < gpu.len() {
        let end = (at + MIRROR_CHUNK).min(gpu.len());
        let (g, s) = (&gpu[at..end], &mut sent[at..end]);
        if g != &*s {
            // Within a changed chunk only the 4-byte words the GPU changed are stored: the guest's CPU may have
            // written the chunk's other bytes while the command buffer ran (shared memory keeps both writers'
            // bytes), and a whole-chunk copy would put the snapshot's back over them. As fast as the copy.
            let mut i = 0;
            while i + 4 <= g.len() {
                let w = u32::from_ne_bytes(g[i..i + 4].try_into().unwrap());
                if w != u32::from_ne_bytes(s[i..i + 4].try_into().unwrap()) {
                    // SAFETY: `at + i..at + i + 4` lies inside this range of the host mapping.
                    unsafe { std::ptr::write_unaligned(host.add(at + i) as *mut u32, w) };
                }
                i += 4;
            }
            for j in i..g.len() {
                if g[j] != s[j] {
                    // SAFETY: `at + j` lies inside this range of the host mapping.
                    unsafe { *host.add(at + j) = g[j] };
                }
            }
            s.copy_from_slice(g);
        }
        at = end;
    }
}

enum Obj {
    Buf(Buffer),
    Tex(Texture),
    Queue(CommandQueue),
    Event(SharedEvent),
    Lib(Library),
    /// a library function with the constant values it was made with
    Func(FunctionDescriptor),
    Pso(ComputePipelineState),
    Sampler(SamplerState),
    Rps(RenderPipelineState),
    /// A render pipeline whose functions did not translate. The app gets a pipeline object anyway: draws with it are
    /// skipped. Refusing it (a nil pipeline) let the app draw with nil, and Apple's MTLSimImplementation in metalhostd
    /// aborts the whole host for that ("Attempting to draw with nil pipeline state"): every app lost its GPU connection
    /// and the screen froze (Watch's Face Gallery, the Pride Weave face's barber_vertex_shader).
    RpsFailed,
    /// The same for a compute pipeline (its dispatches are skipped): "Attempting to dispatch without pipeline set"
    /// aborted metalhostd the same way.
    PsoFailed,
    Dss(DepthStencilState),
}

/// The encoder a command buffer's commands are going into.
enum Enc {
    None,
    // boxed: each encoder is 1-3.5 KB, moved at every encoder change
    Blit(Box<BlitCommandEncoder>),
    Compute(Box<ComputeCommandEncoder>),
    Render(Box<RenderCommandEncoder>),
}

impl Enc {
    fn end(&mut self) -> Res<()> {
        match std::mem::replace(self, Enc::None) {
            Enc::None => {}
            Enc::Blit(b) => b.end_encoding(),
            Enc::Compute(c) => c.end_encoding(),
            Enc::Render(r) => r.end_encoding(),
        }
        Ok(())
    }
}

/// x86Sim: where a VRAM render target's texels go back to: the IOSurface's buffer, at the plane's offset and pitch.
struct Proxy {
    buf: Buffer,
    /// the surface's buffer id, for the mirrors a command buffer reaches
    buf_id: u64,
    offset: u64,
    bpr: u64,
    /// A surface the guest's CPU writes (a texture made without render-target usage: a layer's backing store), whose
    /// VRAM texture is refreshed from the surface when its bytes change: `hash` is the bytes' hash at the last
    /// refresh, `changes` how many checks in a row found them changed, and `volatile` the checks left to skip, each
    /// refreshing without a look, for a surface that changes every frame (video), where the hash would only cost.
    host_written: bool,
    hash: Cell<Option<u64>>,
    changes: Cell<u32>,
    volatile: Cell<u32>,
}

/// A hash of `bytes`, four lanes of multiply-rotate mixing, on four threads past 4 MB (a 15 MB screen in about a
/// millisecond). Only equality matters: a surface whose hash is unchanged is taken as unchanged.
fn bytes_hash(bytes: &[u8]) -> u64 {
    fn lanes(bytes: &[u8]) -> u64 {
        let mut h = [0x243F6A8885A308D3u64, 0x13198A2E03707344, 0xA4093822299F31D0, 0x082EFA98EC4E6C89];
        let mut words = bytes.chunks_exact(8);
        for (i, w) in (&mut words).enumerate() {
            let x = u64::from_le_bytes(w.try_into().unwrap());
            h[i & 3] = (h[i & 3] ^ x).wrapping_mul(0x9E3779B97F4A7C15).rotate_left(29);
        }
        let tail = words.remainder().iter().fold(0u64, |a, &b| (a << 8) | b as u64);
        h.iter().fold(tail ^ bytes.len() as u64, |a, &v| (a ^ v).wrapping_mul(0xD6E8FEB86659FD93).rotate_left(31))
    }
    const THREADS: usize = 4;
    if bytes.len() < 4 << 20 {
        return lanes(bytes);
    }
    let part = (bytes.len() / THREADS) & !7;
    std::thread::scope(|s| {
        let parts: Vec<_> = (0..THREADS)
            .map(|i| {
                let b = if i == THREADS - 1 { &bytes[i * part..] } else { &bytes[i * part..(i + 1) * part] };
                s.spawn(move || lanes(b))
            })
            .collect();
        parts.into_iter().fold(0u64, |a, h| (a ^ h.join().unwrap()).wrapping_mul(0x9E3779B97F4A7C15).rotate_left(23))
    })
}

/// A VRAM render target's surface: memfd (dev, inode, offset of the plane), bytes per row, width, height, pixel format.
type VramKey = (u64, u64, u64, u64, u64, u64, u32);

pub type Sink = Arc<dyn Fn(u32, u64, Vec<u8>) + Send + Sync>;

pub struct State {
    device: Device,
    objs: HashMap<u64, Obj>,
    /// The current encoder's pipeline is an Obj::RpsFailed / PsoFailed: its draws / dispatches are skipped
    skip_draws: Cell<bool>,
    mirrors: HashMap<u64, Mirror>,
    /// The buffers the commands of the command buffer being committed looked up, and the buffers behind the
    /// textures they looked up: the mirrors copied to the GPU before it and back after it (`cb_commit`). The GPU
    /// reads and writes no other; copying every mirror at every commit was most of a phone's time on a device
    /// that imports nothing (Dozen).
    touched: RefCell<std::collections::HashSet<u64>>,
    /// x86Sim: the host-written proxies (`Proxy::host_written`) the command buffer's commands read, checked for a
    /// change of their surface's bytes at its commit
    read_proxies: RefCell<std::collections::HashSet<u64>>,
    /// A texture over a buffer (`tex_new_buf`, not a VRAM proxy) and its views: the buffer's id.
    over: HashMap<u64, u64>,
    /// Each mirror's GPU address range (start -> (end, buffer id)): an address in a command's bytes (`setBytes`)
    /// counts as a reach of its mirror (`reach_in_bytes`).
    mirror_spans: std::collections::BTreeMap<u64, (u64, u64)>,
    /// The client reports what its command buffers reach without naming it (HELLO version >= 2: `C_TOUCH` for the
    /// buffers and textures of argument buffers and of `useHeap`'d heaps). Until it says so (an older metalhostd,
    /// or before HELLO) every mirror is copied around every command buffer, as before `touched` existed.
    reach_reported: bool,
    /// MTLVK_NO_IMPORT=1: no guest buffer is imported, every one is mirrored (what a device that imports nothing,
    /// Dozen, does; for tests of the mirror path on any GPU).
    pub no_import: bool,
    helper: CommandQueue,
    out: Sink,
    pub log: bool,
    /// x86Sim: library bytes (by library id) and (library id, name) by function id, kept so that a refused
    /// render pipeline can be written to var/metal/failed/ and replayed with the metal2vulkan CLI.
    lib_bytes: HashMap<u64, Vec<u8>>,
    func_src: HashMap<u64, (u64, String)>,
    /// The render pipelines that only paint opaque triangles they place by a matrix (`crate::hidden`).
    shapes: HashMap<u64, OpaqueShape>,
    /// The buffers the GPU may have written: what they hold when a command buffer runs is not known at its commit.
    gpu_written: RefCell<std::collections::HashSet<u64>>,
    /// A function wrote through an address: that buffer may be any.
    gpu_writes_anywhere: Cell<bool>,
    /// The buffer slots the pipeline state last set may write, a bit each: of its vertex function, its fragment
    /// function, or its kernel (the stages of `BOUND`).
    writable: Cell<[u32; 3]>,
    /// x86Sim: VRAM render targets (default; MTLVK_VRAM_TARGETS=0 turns them off). A render-target texture over an IOSurface's host pages
    /// is drawn through a device-local texture (`proxies`: texture id -> the host texture), and the texels its
    /// command buffer wrote are copied to the host pages once, at the end of that command buffer. Drawing straight
    /// into host pages makes every blended layer cross PCIe twice (8-12 ms of GPU time for a home-screen frame).
    /// Textures over the same surface pages (`buf_keys`: buffer -> memfd dev/inode/offset) share one VRAM texture;
    /// views of a proxied texture count as it (`proxy_views`).
    vram_targets: bool,
    /// Dozen on an integrated GPU: the copy back runs as the runtime's own kernel. Intel's Direct3D 12 driver takes 1.8 ms
    /// of GPU time to copy an iPhone's screen from its texture into a buffer, the kernel 0.4 ms (Core Ultra 7 155U, WSL 2).
    /// Not on a discrete GPU, where that buffer is across the PCIe bus: the kernel takes about 400 ms there (GeForce RTX
    /// 5070 Ti Laptop, WSL 2), every present waits behind the last and the screen stands still.
    kernel_copies: bool,
    proxies: HashMap<u64, Proxy>,
    /// the set-1 index each texture object holds (given back at OBJ_DEL and when the connection ends)
    idx: HashMap<u64, (IndexClass, u32)>,
    /// the shared state each sampler object holds (`SAMPLERS`; given back at OBJ_DEL and when the connection ends)
    sampler_keys: HashMap<u64, SamplerKey>,
    proxy_views: HashMap<u64, u64>,
    shared_vram: HashMap<VramKey, Texture>,
    /// x86Sim RAM 2: the `shared_vram` key of each proxied texture: the VRAM texture goes with the last proxy of its
    /// surface (it was kept for good: 8 full-screen surfaces, ~100 MB of VRAM, after Settings and Maps).
    proxy_keys: HashMap<u64, VramKey>,
    /// x86Sim: the surfaces drawn through a VRAM texture (a render-target proxy was made over them): a host-written
    /// proxy over one shares that texture, which holds what the GPU drew, so its bytes are not checked for a change
    drawn: std::collections::HashSet<VramKey>,
    buf_keys: HashMap<u64, (u64, u64, u64)>,
    written: RefCell<std::collections::BTreeSet<u64>>,
    stats_seen: u32,
    /// x86Sim RAM 2: what each buffer/texture id is and roughly how many bytes of its own memory it holds
    /// ([`Kind`]), for the `mtlvk stats:` line.
    kinds: HashMap<u64, (Kind, u64)>,
    /// x86Sim (issue #37): this connection's number, and the function names of each pipeline state, for the
    /// watchdog's summary of a command buffer not complete in time (`crate::hang`).
    pub conn: usize,
    /// the client process (SO_PEERCRED: host pid and its program) and the command buffers it committed, for the
    /// SIGUSR1 stats: which process keeps the GPU busy
    pub peer: String,
    commits: u64,
    pso_names: HashMap<u64, String>,
}

/// x86Sim RAM 2: where a buffer's or texture's bytes live.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    /// a buffer the runtime allocated (no fd): host-visible system memory
    BufOwn,
    /// a guest memfd imported without a copy (VK_EXT_external_memory_host): the guest's pages
    BufImported,
    /// a guest memfd the runtime mirrors in its own memory (import refused)
    BufMirror,
    /// a snapshot copy metalhostd syncs with BUF_WRITE/BUF_READ
    BufCopy,
    /// a texture with memory of its own, Private (VRAM)
    TexPrivate,
    /// a texture with memory of its own, host-visible
    TexShared,
    /// a texture over a buffer's bytes (an IOSurface plane): no memory of its own
    TexOverBuf,
    /// a texture view
    TexView,
    /// a VRAM proxy of an IOSurface render target
    TexProxy,
}

fn tex_bytes(d: &TextureDescriptor) -> u64 {
    let base = d.width as u64 * d.height as u64 * d.depth as u64 * d.array_length as u64 * d.sample_count as u64 * 4;
    if d.mipmap_level_count > 1 {
        base * 4 / 3
    } else {
        base
    }
}

impl Drop for State {
    fn drop(&mut self) {
        self.objs.clear();
        for (_, (class, i)) in self.idx.drain() {
            release_index(class, i);
        }
        for (_, key) in self.sampler_keys.drain() {
            give_sampler(&key);
        }
    }
}

/// x86Sim Speed 7: SIGUSR1 bumps this; each connection prints its object counts on its next request.
pub static STATS_REQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

impl State {
    fn print_stats(&self) {
        let mut n = [0usize; 10];
        let mut buf_bytes = 0u64;
        for o in self.objs.values() {
            let k = match o {
                Obj::Buf(b) => {
                    buf_bytes += b.length();
                    0
                }
                Obj::Tex(_) => 1,
                Obj::Queue(_) => 2,
                Obj::Event(_) => 3,
                Obj::Lib(_) => 4,
                Obj::Func(_) => 5,
                Obj::Pso(_) | Obj::PsoFailed => 6,
                Obj::Sampler(_) => 7,
                Obj::Rps(_) | Obj::RpsFailed => 8,
                Obj::Dss(_) => 9,
            };
            n[k] += 1;
        }
        let lib: usize = self.lib_bytes.values().map(|v| v.len()).sum();
        let mirror: usize = self.mirrors.values().map(|m| m.len).sum();
        let mut by: std::collections::BTreeMap<String, (u64, u64)> = Default::default();
        for (k, b) in self.kinds.values() {
            let e = by.entry(format!("{k:?}")).or_default();
            e.0 += 1;
            e.1 += b;
        }
        let shared_vram: u64 = self.shared_vram.values().map(|t| t.descriptor().width as u64 * t.descriptor().height as u64 * 4).sum();
        let kinds: Vec<String> = by.iter().map(|(k, (n, b))| format!("{k} {n}/{}MB", b >> 20)).collect();
        eprintln!("mtlvk stats: kinds [{}] shared_vram {} MB", kinds.join(", "), shared_vram >> 20);
        eprintln!(
            "mtlvk stats: buf {} ({} MB) tex {} queue {} event {} lib {} func {} pso {} sampler {} rps {} dss {} | lib_bytes {} ({} MB) func_src {} mirrors {} ({} MB) proxies {} shared_vram {}",
            n[0],
            buf_bytes >> 20,
            n[1],
            n[2],
            n[3],
            n[4],
            n[5],
            n[6],
            n[7],
            n[8],
            n[9],
            self.lib_bytes.len(),
            lib >> 20,
            self.func_src.len(),
            self.mirrors.len(),
            mirror >> 20,
            self.proxies.len(),
            self.shared_vram.len()
        );
        // the runtime's cumulative counts (pipelines made and the waits for them, translations, GPU time, ...): two
        // dumps' difference is what happened between them (SIGUSR1 before and after a lag)
        eprintln!("mtlvk stats: conn{} {}: {} command buffers committed", self.conn, self.peer, self.commits);
        eprintln!("mtlvk metrics: {:?}", self.device.counters().metrics());
    }
}

const PAGE: u64 = 4096;
static DUMPED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
/// x86Sim: smallest render target (in pixels) drawn in VRAM (MTLVK_VRAM_MIN_PIXELS, default 1,000,000: the screen
/// and the compositor's full-size passes). Smaller surfaces stay in their host pages: iconservicesagent's icons
/// (CPU-written surfaces it later draws into) came out gray when proxied, as the proxy missed the CPU's writes.
static VRAM_MIN_PIXELS: std::sync::LazyLock<u64> = std::sync::LazyLock::new(|| std::env::var("MTLVK_VRAM_MIN_PIXELS").ok().and_then(|v| v.parse().ok()).unwrap_or(1_000_000));

/// x86Sim: MTLVK_MIRROR_ALL=1: every mirror is copied to the GPU before each command buffer and back after it, not
/// only those it reaches (the behaviour before `touched`; for an app that reaches buffers in ways mtlvk cannot see).
static MIRROR_ALL: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| std::env::var("MTLVK_MIRROR_ALL").is_ok_and(|v| v != "0"));

/// x86Sim: MTLVK_MIRROR_CHANGED=0: a mirror is copied back to its host pages whole after a command buffer, not only
/// the chunks the GPU changed (`Mirror::to_host`).
static MIRROR_CHANGED: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| std::env::var("MTLVK_MIRROR_CHANGED").map(|v| v != "0").unwrap_or(true));

/// x86Sim: a new render or compute pipeline state's main `VkPipeline`s are made on one of these threads right after
/// the state's creation has answered (metal2vulkan-runtime's `finish_pipeline`, which the runtime leaves to its
/// consumer on a thread of the consumer's own), as Metal compiles a state when it is made. Without them each pipeline
/// was made by the first draw or dispatch that used it, on the thread that encodes the render server's frames: a
/// first-use wait (`Metrics::first_use_unfinished_waits`) in the middle of a frame. A draw that comes while its
/// pipeline is still being made here waits for that make instead of starting its own.
const FINISHERS: usize = 2;
enum Finish {
    Render(RenderPipelineState),
    Compute(ComputePipelineState),
}
static FINISHER: std::sync::LazyLock<Option<std::sync::mpsc::Sender<Finish>>> = std::sync::LazyLock::new(|| {
    let (tx, rx) = std::sync::mpsc::channel::<Finish>();
    let rx = Arc::new(Mutex::new(rx));
    for i in 0..FINISHERS {
        let rx = rx.clone();
        let spawned = std::thread::Builder::new().name(format!("mtlvk-finish{i}")).spawn(move || loop {
            // the lock is held only while waiting for the next job, not while making it
            let job = rx.lock().unwrap_or_else(|e| e.into_inner()).recv();
            let r = match job {
                Ok(Finish::Render(s)) => s.finish_pipeline(),
                Ok(Finish::Compute(s)) => s.finish_pipeline(),
                Err(_) => return,
            };
            if let Err(e) = r {
                // the first draw that needs the pipeline makes it again, and answers the driver's error if that fails too
                eprintln!("mtlvk: finish_pipeline: {e}");
            }
        });
        if let Err(e) = spawned {
            eprintln!("mtlvk: no pipeline finisher thread ({e}): pipelines are made at their first use");
            return None;
        }
    }
    Some(tx)
});
/// Queues `job` for a finisher thread (none: its first use makes the pipeline).
fn finish_later(job: Finish) {
    if let Some(tx) = FINISHER.as_ref() {
        let _ = tx.send(job);
    }
}

/// x86Sim: MTLVK_TIMING=1: per command buffer, the time to encode it (CB_COMMIT received -> committed), from commit
/// to the completed handler, and the GPU's own time; a summary (avg/p50/p95/max in ms) every 300 command buffers.
static TIMING: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| std::env::var_os("MTLVK_TIMING").is_some());
/// MTLVK_TIMING=2: a line per command buffer too, its stages on the GPU's clock (CLOCK_MONOTONIC, as the runtime's
/// GPU timestamps): encode, commit to GPU start, GPU run, GPU end to its completed handler, and its mirror copies.
static TIMING_CB: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| std::env::var("MTLVK_TIMING").is_ok_and(|v| v == "2"));
fn mono_ns() -> u64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: a plain clock read into our own timespec.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64
}
static TIMES: Mutex<Vec<(f64, f64, f64)>> = Mutex::new(Vec::new());
fn timing_add(enc: f64, done: f64, gpu: f64) {
    let mut t = TIMES.lock().unwrap();
    t.push((enc, done, gpu));
    if t.len() < 300 {
        return;
    }
    let col = |f: &dyn Fn(&(f64, f64, f64)) -> f64| {
        let mut v: Vec<f64> = t.iter().map(f).collect();
        v.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let avg = v.iter().sum::<f64>() / v.len() as f64;
        format!("avg {:.2} p50 {:.2} p95 {:.2} max {:.2}", avg, v[v.len() / 2], v[v.len() * 95 / 100], v[v.len() - 1])
    };
    eprintln!("mtlvk timing ({} cbs, ms): encode {} | commit->done {} | gpu {}", t.len(), col(&|x| x.0), col(&|x| x.1), col(&|x| x.2));
    t.clear();
}

/// With MTLVK_TIMING: per command buffer, the mirrors copied to the GPU before it and back after it, in MB and ms;
/// a summary every 300 command buffers.
static MIRROR_TIMES: Mutex<Vec<(f64, f64, f64, f64)>> = Mutex::new(Vec::new());
fn mirror_timing_add(up_mb: f64, up_ms: f64, down_mb: f64, down_ms: f64) {
    let mut t = MIRROR_TIMES.lock().unwrap();
    t.push((up_mb, up_ms, down_mb, down_ms));
    if t.len() < 300 {
        return;
    }
    let col = |f: &dyn Fn(&(f64, f64, f64, f64)) -> f64| {
        let mut v: Vec<f64> = t.iter().map(f).collect();
        v.sort_by(|a, b| a.partial_cmp(b).unwrap());
        format!("avg {:.2} p50 {:.2} max {:.2}", v.iter().sum::<f64>() / v.len() as f64, v[v.len() / 2], v[v.len() - 1])
    };
    eprintln!(
        "mtlvk mirrors ({} cbs): up MB {} | up ms {} | down MB {} | down ms {}",
        t.len(),
        col(&|x| x.0),
        col(&|x| x.1),
        col(&|x| x.2),
        col(&|x| x.3)
    );
    t.clear();
}

impl State {
    pub fn new(device: Device, out: Sink) -> Res<State> {
        let helper = device.new_command_queue(64).map_err(err("helper queue"))?;
        let vram_targets = std::env::var("MTLVK_VRAM_TARGETS").map(|v| v != "0").unwrap_or(true);
        if vram_targets {
            eprintln!("mtlvk: render targets over IOSurfaces are drawn in VRAM (MTLVK_VRAM_TARGETS)");
        }
        let kernel_copies = on_integrated_dozen(&device);
        Ok(State {
            device,
            objs: HashMap::new(),
            skip_draws: Cell::new(false),
            mirrors: HashMap::new(),
            touched: Default::default(),
            read_proxies: Default::default(),
            over: HashMap::new(),
            mirror_spans: Default::default(),
            reach_reported: false,
            no_import: std::env::var("MTLVK_NO_IMPORT").is_ok_and(|v| v != "0"),
            helper,
            out,
            log: std::env::var_os("MTLVK_LOG").is_some(),
            lib_bytes: HashMap::new(),
            func_src: HashMap::new(),
            shapes: HashMap::new(),
            gpu_written: Default::default(),
            gpu_writes_anywhere: Cell::new(false),
            writable: Cell::new([0; 3]),
            vram_targets,
            kernel_copies,
            proxies: HashMap::new(),
            idx: HashMap::new(),
            sampler_keys: HashMap::new(),
            proxy_views: HashMap::new(),
            shared_vram: HashMap::new(),
            proxy_keys: HashMap::new(),
            drawn: Default::default(),
            buf_keys: HashMap::new(),
            written: Default::default(),
            stats_seen: 0,
            kinds: HashMap::new(),
            conn: 0,
            peer: String::new(),
            commits: 0,
            pso_names: HashMap::new(),
        })
    }

    /// x86Sim: note that a command writes texture `id` (a proxied one is copied back at the end of the command
    /// buffer).
    fn mark(&self, id: u64) {
        let id = *self.proxy_views.get(&id).unwrap_or(&id);
        if self.proxies.contains_key(&id) {
            self.written.borrow_mut().insert(id);
        }
    }

    fn buf(&self, id: u64) -> Res<&Buffer> {
        match self.objs.get(&id) {
            Some(Obj::Buf(b)) => {
                self.touched.borrow_mut().insert(id);
                Ok(b)
            }
            _ => Err(format!("no buffer {id:#x}")),
        }
    }
    fn tex(&self, id: u64) -> Res<&Texture> {
        match self.objs.get(&id) {
            Some(Obj::Tex(t)) => {
                if let Some(&buf) = self.over.get(&id) {
                    self.touched.borrow_mut().insert(buf);
                }
                let root = *self.proxy_views.get(&id).unwrap_or(&id);
                if self.proxies.get(&root).is_some_and(|p| p.host_written) {
                    self.read_proxies.borrow_mut().insert(root);
                }
                Ok(t)
            }
            _ => Err(format!("no texture {id:#x}")),
        }
    }
    /// `C_TOUCH`: a buffer or texture the command buffer's shaders may reach without a command naming it (through
    /// an argument buffer or a heap): looked up as a command naming it would (`buf` / `tex`: its mirror, a texture's
    /// buffer). A VRAM render target a shader can write (ShaderWrite usage) counts as written: it is copied back to
    /// its surface. An id already deleted is no error (the argument buffer may still hold a released resource's
    /// address).
    fn touch(&self, id: u64) {
        match self.objs.get(&id) {
            Some(Obj::Buf(_)) => {
                let _ = self.buf(id);
            }
            Some(Obj::Tex(t)) => {
                if t.descriptor().usage.contains(TextureUsage::SHADER_WRITE) {
                    self.mark(id);
                }
                let _ = self.tex(id);
            }
            _ => {}
        }
    }
    /// A command's bytes (`setBytes`) that hold a mirror's GPU address: the shader can reach that buffer through
    /// it. Metal wants such a buffer declared (`useResource:`, which marks it already); this also covers an app
    /// that leaves it out. Every 8-byte-aligned word is looked up (a handful per call, nothing without mirrors).
    fn reach_in_bytes(&self, bytes: &[u8]) {
        if self.mirror_spans.is_empty() || !self.reach_reported {
            return;
        }
        for w in bytes.chunks_exact(8) {
            let a = u64::from_le_bytes(w.try_into().unwrap());
            if a == 0 {
                continue;
            }
            if let Some((_, &(end, id))) = self.mirror_spans.range(..=a).next_back() {
                if a < end {
                    self.touched.borrow_mut().insert(id);
                }
            }
        }
    }
    /// Whether every mirror is copied around each command buffer: an older client that does not report what is
    /// reached without being named, or MTLVK_MIRROR_ALL=1.
    fn mirror_all(&self) -> bool {
        *MIRROR_ALL || !self.reach_reported
    }
    fn lib(&self, id: u64) -> Res<&Library> {
        match self.objs.get(&id) {
            Some(Obj::Lib(l)) => Ok(l),
            _ => Err(format!("no library {id:#x}")),
        }
    }
    fn func(&self, id: u64) -> Res<&FunctionDescriptor> {
        match self.objs.get(&id) {
            Some(Obj::Func(f)) => Ok(f),
            _ => Err(format!("no function {id:#x}")),
        }
    }
    fn pso(&self, id: u64) -> Res<&ComputePipelineState> {
        match self.objs.get(&id) {
            Some(Obj::Pso(p)) => Ok(p),
            _ => Err(format!("no compute pipeline state {id:#x}")),
        }
    }
    fn sampler(&self, id: u64) -> Res<&SamplerState> {
        match self.objs.get(&id) {
            Some(Obj::Sampler(p)) => Ok(p),
            _ => Err(format!("no sampler {id:#x}")),
        }
    }
    fn rps(&self, id: u64) -> Res<&RenderPipelineState> {
        match self.objs.get(&id) {
            Some(Obj::Rps(p)) => Ok(p),
            _ => Err(format!("no render pipeline state {id:#x}")),
        }
    }
    fn dss(&self, id: u64) -> Res<&DepthStencilState> {
        match self.objs.get(&id) {
            Some(Obj::Dss(p)) => Ok(p),
            _ => Err(format!("no depth-stencil state {id:#x}")),
        }
    }
    fn event(&self, id: u64) -> Res<&SharedEvent> {
        match self.objs.get(&id) {
            Some(Obj::Event(e)) => Ok(e),
            _ => Err(format!("no event {id:#x}")),
        }
    }

    /// Handles one request. Returns the reply payload for requests that have one. `fd` (the SCM_RIGHTS fd that
    /// came with the message) is closed when the request is done with it.
    pub fn handle(&mut self, op: u32, p: &[u8], fd: Option<OwnedFd>) -> Option<Vec<u8>> {
        let stats_req = STATS_REQ.load(std::sync::atomic::Ordering::Relaxed);
        if stats_req != self.stats_seen {
            self.stats_seen = stats_req;
            self.print_stats();
        }
        let mut r = Rd::new(p);
        let mut w = Wr::default();
        match op {
            HELLO => {
                // x86Sim: the client's version (2: it reports what its command buffers reach without naming it,
                // C_TOUCH); the reply ends with what this mtlvk takes (FEATURE_*), which an older client ignores
                let version = r.u32();
                self.reach_reported = version >= 2;
                if self.log {
                    eprintln!("mtlvk: client version {version}: {}", if self.reach_reported { "copies only the mirrors a command buffer reaches" } else { "copies every mirror around each command buffer" });
                }
                let (dev_name, registry) = device_identity(&self.device);
                let name = format!("{dev_name} (Vulkan, x86Sim)");
                w.u64(registry).u64(4 << 30).u64(metal2vulkan_runtime::MAX_BUFFER_LENGTH).u32(self.device.has_unified_memory() as u32).u32(name.len() as u32).bytes(name.as_bytes());
                w.u32(FEATURE_TOUCH);
                Some(w.0)
            }
            BUF_NEW => {
                let (id, length, options, off, has_fd, shared) = (r.u64(), r.u64(), r.u64(), r.u64(), r.u32(), r.u32());
                let (status, copied) = match self.buf_new(id, length, options, off, if has_fd != 0 { fd } else { None }, shared != 0) {
                    Ok(c) => (0, c as u32),
                    Err(e) => {
                        eprintln!("mtlvk: BUF_NEW {id:#x} len {length}: {e}");
                        (-1, 0)
                    }
                };
                let gpu = self.buf(id).map(|b| b.gpu_address()).unwrap_or(0);
                w.i32(status).u32(copied).u64(gpu);
                Some(w.0)
            }
            OBJ_DEL => {
                let id = r.u64();
                self.objs.remove(&id);
                if let Some(m) = self.mirrors.remove(&id) {
                    self.mirror_spans.remove(&m.buffer.gpu_address());
                }
                self.proxies.remove(&id);
                self.over.remove(&id);
                self.proxy_views.remove(&id);
                self.buf_keys.remove(&id);
                // x86Sim Speed 7: these were never dropped (a released library kept its bytes for good)
                self.lib_bytes.remove(&id);
                self.func_src.remove(&id);
                self.shapes.remove(&id);
                self.gpu_written.borrow_mut().remove(&id);
                self.kinds.remove(&id);
                let mut held = self.idx.remove(&id);
                if let Some(k) = self.proxy_keys.remove(&id) {
                    match self.proxy_keys.iter().find(|(_, o)| **o == k).map(|(o, _)| *o) {
                        // the shared VRAM texture lives on in another proxy: its index goes with it
                        Some(other) => {
                            if let Some(h) = held.take() {
                                self.hold_index(other, h.0, Some(h.1));
                            }
                        }
                        None => {
                            self.shared_vram.remove(&k);
                            self.drawn.remove(&k);
                        }
                    }
                }
                if let Some((class, i)) = held {
                    release_index(class, i);
                }
                if let Some(key) = self.sampler_keys.remove(&id) {
                    give_sampler(&key);
                }
                None
            }
            TEX_NEW => {
                let id = r.u64();
                let (status, rid) = match self.tex_new(id, &mut r) {
                    Ok(rid) => (0, rid),
                    Err(e) => {
                        eprintln!("mtlvk: TEX_NEW {id:#x}: {e}");
                        (-1, 0)
                    }
                };
                w.i32(status).u32(0).u64(rid);
                Some(w.0)
            }
            TEX_REPLACE => {
                if let Err(e) = self.tex_replace(&mut r) {
                    eprintln!("mtlvk: TEX_REPLACE: {e}");
                }
                None
            }
            TEX_GETBYTES => {
                match self.tex_getbytes(&mut r) {
                    Ok(data) => {
                        w.i32(0).u32(0).u64(data.len() as u64).bytes(&data);
                    }
                    Err(e) => {
                        eprintln!("mtlvk: TEX_GETBYTES: {e}");
                        w.i32(-1).u32(0).u64(0);
                    }
                }
                Some(w.0)
            }
            QUEUE_NEW => {
                let id = r.u64();
                match self.device.new_command_queue(64) {
                    Ok(q) => {
                        self.objs.insert(id, Obj::Queue(q));
                    }
                    Err(e) => eprintln!("mtlvk: QUEUE_NEW: {e}"),
                }
                None
            }
            CB_COMMIT => {
                self.commits += 1;
                let (queue, cb) = (r.u64(), r.u64());
                if let Err(e) = self.cb_commit(queue, cb, &mut r) {
                    eprintln!("mtlvk: command buffer {cb:#x}: {e}");
                    let mut ev = Wr::default();
                    ev.u64(cb).u32(5).u32(1).f64(0.0).f64(0.0);
                    (self.out)(EV_CB_DONE, 0, ev.0);
                }
                None
            }
            EVENT_NEW => {
                let id = r.u64();
                match self.device.new_shared_event() {
                    Ok(e) => {
                        self.objs.insert(id, Obj::Event(e));
                    }
                    Err(e) => eprintln!("mtlvk: EVENT_NEW: {e}"),
                }
                None
            }
            EVENT_SET => {
                let (id, v) = (r.u64(), r.u64());
                match self.event(id) {
                    Ok(e) => e.set_signaled_value(v),
                    Err(e) => eprintln!("mtlvk: EVENT_SET: {e}"),
                }
                None
            }
            EVENT_GET => {
                let id = r.u64();
                w.u64(self.event(id).map(|e| e.signaled_value()).unwrap_or(0));
                Some(w.0)
            }
            BUF_WRITE => {
                let (id, off, len) = (r.u64(), r.u64(), r.u64());
                let data = r.rest();
                if let Ok(b) = self.buf(id) {
                    if let (Some(c), true) = (b.contents(), off < b.length()) {
                        let n = (len as usize).min(data.len()).min((b.length() - off) as usize);
                        // SAFETY: n bytes inside the buffer's contents.
                        unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), c.as_ptr().add(off as usize), n) };
                    }
                }
                None
            }
            BUF_READ => {
                let (id, off, len) = (r.u64(), r.u64(), r.u64());
                match self.buf(id).ok().and_then(|b| b.contents().map(|c| (c, b.length()))) {
                    Some((c, blen)) if off.checked_add(len).is_some_and(|end| end <= blen) => {
                        w.i32(0).u32(0);
                        // SAFETY: inside the buffer.
                        w.bytes(unsafe { std::slice::from_raw_parts(c.as_ptr().add(off as usize), len as usize) });
                    }
                    _ => {
                        w.i32(-1).u32(0);
                    }
                }
                Some(w.0)
            }
            SYNC => Some(Vec::new()),
            LIB_NEW => {
                let (id, len) = (r.u64(), r.u64());
                let data = r.bytes(len as usize);
                match Library::parse(data) {
                    Ok(l) => {
                        // Metal's functionNames omits a Core Image library's extern functions
                        let funcs: Vec<(u32, String)> = l.functions().filter(|f| !matches!(f.stage, FunctionStage::Extern)).map(|f| (function_type(f.stage), f.name.to_string())).collect();
                        let names: Vec<&str> = funcs.iter().map(|f| f.1.as_str()).collect();
                        w.i32(0).u32(funcs.len() as u32);
                        for (ty, n) in &funcs {
                            w.u32(*ty).text(n);
                        }
                        if self.log {
                            eprintln!("mtlvk: library {id:#x}: {len} bytes, functions {names:?}");
                        }
                        self.objs.insert(id, Obj::Lib(l));
                        self.lib_bytes.insert(id, data.to_vec());
                    }
                    Err(e) => {
                        eprintln!("mtlvk: LIB_NEW {id:#x} ({len} bytes): {e}");
                        w.i32(-1).u32(0).text(&e.to_string());
                    }
                }
                Some(w.0)
            }
            FUNC_NEW => {
                let id = r.u64();
                match self.func_new(id, &mut r) {
                    Ok(ty) => {
                        w.i32(0).u32(ty);
                    }
                    Err(e) => {
                        eprintln!("mtlvk: FUNC_NEW {id:#x}: {e}");
                        w.i32(-1).u32(0).text(&e);
                    }
                }
                Some(w.0)
            }
            CPS_NEW => {
                let (id, f, max_total, multiple) = (r.u64(), r.u64(), r.u32(), r.u32());
                // x86Sim: an optional stage input descriptor follows (older metalhostd sends none)
                let stage_input = if r.at < r.b.len() { stage_input_desc(&mut r) } else { Ok(None) };
                match stage_input.and_then(|si| self.cps_new(id, f, max_total, multiple != 0, si)) {
                    Ok((tew, max, stat)) => {
                        w.i32(0).u32(tew).u32(max).u32(stat);
                    }
                    Err(e) => {
                        eprintln!("mtlvk: CPS_NEW {id:#x}: {e} (its dispatches are skipped)");
                        self.objs.insert(id, Obj::PsoFailed);
                        let max = if max_total == 0 { 1024 } else { max_total.min(1024) };
                        w.i32(0).u32(32).u32(max).u32(0);
                    }
                }
                Some(w.0)
            }
            SAMPLER_NEW => {
                let id = r.u64();
                match self.sampler_new(id, &mut r) {
                    Ok(rid) => {
                        w.i32(0).u32(0).u64(rid);
                    }
                    Err(e) => {
                        eprintln!("{} mtlvk: conn{}: SAMPLER_NEW {id:#x}: {e}", log_time(), self.conn);
                        w.i32(-1).u32(0).u64(0);
                    }
                }
                Some(w.0)
            }
            RPS_NEW => {
                let id = r.u64();
                match self.rps_new(id, &mut r) {
                    Ok(()) => {
                        w.i32(0).u32(0);
                    }
                    Err(e) => {
                        eprintln!("mtlvk: RPS_NEW {id:#x}: {e} (its draws are skipped)");
                        self.objs.insert(id, Obj::RpsFailed);
                        w.i32(0).u32(0);
                    }
                }
                Some(w.0)
            }
            DSS_NEW => {
                let id = r.u64();
                match self.dss_new(id, &mut r) {
                    Ok(()) => {
                        w.i32(0).u32(0);
                    }
                    Err(e) => {
                        eprintln!("mtlvk: DSS_NEW {id:#x}: {e}");
                        w.i32(-1).u32(0);
                    }
                }
                Some(w.0)
            }
            TEX_NEW_BUF => {
                let (id, buf) = (r.u64(), r.u64());
                let (status, rid) = match self.tex_new_buf(id, buf, &mut r) {
                    Ok(rid) => (0, rid),
                    Err(e) => {
                        eprintln!("mtlvk: TEX_NEW_BUF {id:#x}: {e}");
                        (-1, 0)
                    }
                };
                w.i32(status).u32(0).u64(rid);
                Some(w.0)
            }
            TEX_VIEW => {
                let (id, parent) = (r.u64(), r.u64());
                let (status, rid) = match self.tex_view(id, parent, &mut r) {
                    Ok(rid) => (0, rid),
                    Err(e) => {
                        eprintln!("mtlvk: TEX_VIEW {id:#x} of {parent:#x}: {e}");
                        (-1, 0)
                    }
                };
                w.i32(status).u32(0).u64(rid);
                Some(w.0)
            }
            _ => {
                eprintln!("mtlvk: unknown op {op}");
                None
            }
        }
    }

    /// Returns whether the buffer is a copy (metalhostd must BUF_WRITE/BUF_READ it).
    fn buf_new(&mut self, id: u64, length: u64, options: u64, off: u64, fd: Option<OwnedFd>, shared: bool) -> Res<bool> {
        // Pages from metalhostd are host memory whatever storage mode the app asked for (Private buffers too, for
        // now): every buffer is Shared.
        let _ = options;
        let Some(fd) = fd else {
            let b = own_buffer(&self.device, length)?;
            self.objs.insert(id, Obj::Buf(b));
            self.kinds.insert(id, (Kind::BufOwn, length));
            return Ok(false);
        };
        if self.vram_targets {
            // SAFETY: fstat of the fd we were given.
            let mut st: libc::stat = unsafe { std::mem::zeroed() };
            if unsafe { libc::fstat(fd.as_raw_fd(), &mut st) } == 0 {
                self.buf_keys.insert(id, (st.st_dev as u64, st.st_ino as u64, off));
            }
        }
        let map_off = off & !(PAGE - 1);
        let delta = off - map_off;
        let map_len = ((delta + length.max(1) + PAGE - 1) & !(PAGE - 1)) as usize;
        // SAFETY: mapping a memfd we were given.
        let base = unsafe { libc::mmap(std::ptr::null_mut(), map_len, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, fd.as_raw_fd(), map_off as libc::off_t) };
        if base == libc::MAP_FAILED {
            return Err(format!("mmap {map_len} at {map_off}: {}", std::io::Error::last_os_error()));
        }
        let map = Arc::new(Mapping { base: base.cast(), len: map_len });
        // SAFETY: inside the mapping.
        let ptr = unsafe { map.base.add(delta as usize) };
        if shared && self.no_import {
            if crate::bufstate::mirrored("import off (MTLVK_NO_IMPORT)") {
                eprintln!("mtlvk: buffer {id:#x}: import off (MTLVK_NO_IMPORT); mirroring it and every buffer after it");
            }
        } else if shared {
            // The whole mapping (page-aligned, whole pages: NVIDIA's and RADV's minImportedHostPointerAlignment is the
            // page) is imported as one block, the buffer placed at the plane's offset in it. By its address first
            // (VK_EXT_external_memory_host); where that is refused (amdgpu: libdrm asks USERPTR_ANONONLY, and these
            // pages are shmem), as a udmabuf of the same memfd range (issue #39). Once udmabuf took a buffer whose
            // address import was refused, udmabuf goes first.
            let host = |this: &Self| {
                let keep = map.clone();
                // SAFETY: the pages stay mapped (and writable) until the release drops `keep`, which the runtime runs
                // once the block and every command buffer that used it are gone.
                unsafe { this.device.import_host_memory(NonNull::new(map.base).unwrap(), map_len as u64, Some(Box::new(move || drop(keep)))) }
                    .and_then(|(block, _)| this.device.new_buffer(block.id, delta, length.max(1), None))
                    .map_err(|e| e.to_string())
            };
            let dmabuf = |this: &Self| {
                let dfd = crate::udmabuf::create(fd.as_raw_fd(), map_off, map_len as u64)?;
                // The guest reaches the bytes through its own mapping of the memfd; ours is kept for the life of the
                // block as for an address import. Such a block has no `contents` (only debug logs read it here).
                let keep = map.clone();
                this.device
                    .import_dma_buf((dfd, map_len as u64), map_len as u64, Some(Box::new(move || drop(keep))))
                    .and_then(|(block, _)| this.device.new_buffer(block.id, delta, length.max(1), None))
                    .map_err(|e| format!("import_dma_buf: {e}"))
            };
            use std::sync::atomic::Ordering::Relaxed;
            let r = if crate::udmabuf::FIRST.load(Relaxed) {
                dmabuf(self).map(|b| (b, "a udmabuf")).or_else(|e1| host(self).map(|b| (b, "its address")).map_err(|e2| format!("{e1}; {e2}")))
            } else {
                host(self).map(|b| (b, "its address")).or_else(|e1| {
                    let r = dmabuf(self).map(|b| (b, "a udmabuf"));
                    if r.is_ok() {
                        eprintln!("mtlvk: buffer {id:#x}: address import refused ({e1}); imported as a udmabuf, as are the buffers after it");
                        crate::udmabuf::FIRST.store(true, Relaxed);
                    }
                    r.map_err(|e2| format!("{e1}; udmabuf: {e2}"))
                })
            };
            drop(fd);
            match r {
                Ok((b, how)) => {
                    crate::bufstate::imported(how == "a udmabuf");
                    if self.log {
                        eprintln!("mtlvk: buffer {id:#x}: {length} bytes imported without a copy, as {how}");
                    }
                    self.objs.insert(id, Obj::Buf(b));
                    self.kinds.insert(id, (Kind::BufImported, length));
                    return Ok(false);
                }
                // the reason in full the first time it comes up; later ones only count (mtlvk stats, <socket>.state)
                Err(e) => {
                    if crate::bufstate::mirrored(&e) {
                        eprintln!("mtlvk: buffer {id:#x}: import refused ({e}); mirroring it (further buffers refused for the same reason are mirrored without a line)");
                    }
                }
            }
        }
        let b = own_buffer(&self.device, length)?;
        let m = Mirror { buffer: b.clone(), _map: map, ptr: ptr as usize, len: length as usize, sent: Default::default() };
        m.to_gpu();
        self.objs.insert(id, Obj::Buf(b));
        self.kinds.insert(id, (if shared { Kind::BufMirror } else { Kind::BufCopy }, length));
        if shared {
            let a = m.buffer.gpu_address();
            self.mirror_spans.insert(a, (a + length.max(1), id));
            self.mirrors.insert(id, m);
            Ok(false)
        } else {
            // a snapshot: metalhostd's pages are not these; it copies with BUF_WRITE/BUF_READ
            Ok(true)
        }
    }

    /// A function of a library, specialized with the constant values that come with it.
    fn func_new(&mut self, id: u64, r: &mut Rd) -> Res<u32> {
        let lib = r.u64();
        let (name_len, nconst) = (r.u32(), r.u32());
        let name = String::from_utf8_lossy(r.bytes(name_len as usize)).into_owned();
        let mut consts = FunctionConstantValues::defaults();
        for _ in 0..nconst {
            let (index, ty, size, nl) = (r.u32(), r.u32(), r.u32(), r.u32());
            let cname = String::from_utf8_lossy(r.bytes(nl as usize)).into_owned();
            let bytes = r.bytes(size as usize).to_vec();
            let v = FunctionConstantValue::new(DataType::try_from(ty).map_err(err("constant type"))?, bytes);
            consts = if index == u32::MAX { consts.with_name(cname, v) } else { consts.with_index(index, v) };
        }
        if r.short {
            return Err("truncated FUNC_NEW".into());
        }
        let l = self.lib(lib)?;
        let func = l.function(&name).map_err(err("new_function"))?;
        let ty = function_type(func.info().stage);
        let mut f = FunctionDescriptor::new(func).with_specialized(nconst != 0);
        f.constants = consts;
        if self.log {
            eprintln!("mtlvk: function {id:#x}: {name} type {ty} ({nconst} constants)");
        }
        self.objs.insert(id, Obj::Func(f));
        self.func_src.insert(id, (lib, name));
        Ok(ty)
    }

    fn cps_new(&mut self, id: u64, f: u64, max_total: u32, multiple: bool, stage_input: Option<StageInputDescriptor>) -> Res<(u32, u32, u32)> {
        if let Some((_, name)) = self.func_src.get(&f) {
            self.pso_names.insert(id, name.clone());
        }
        let f = self.func(f)?;
        let mut desc = ComputePipelineDescriptor::new(StageSource::Function(f.clone()));
        desc.max_total_threads_per_threadgroup = if max_total == 0 { None } else { Some(max_total) };
        desc.threadgroup_size_is_multiple_of_execution_width = multiple;
        if self.log {
            if let Some(si) = &stage_input {
                eprintln!("mtlvk: compute pipeline {id:#x}: stage input {si:?}");
            }
        }
        desc.stage_input = stage_input;
        let t0 = std::time::Instant::now();
        let p = self.device.new_compute_pipeline_state(&desc, sampler_ids).map_err(err("new_compute_pipeline_state"))?;
        let r = (p.thread_execution_width(), p.max_total_threads_per_threadgroup(), p.static_threadgroup_memory_length());
        if self.log {
            eprintln!("mtlvk: compute pipeline {id:#x}: width {} max {} static tg {} ({:.1} ms)", r.0, r.1, r.2, t0.elapsed().as_secs_f64() * 1e3);
        }
        finish_later(Finish::Compute(p.clone()));
        self.objs.insert(id, Obj::Pso(p));
        Ok(r)
    }

    fn sampler_new(&mut self, id: u64, r: &mut Rd) -> Res<u64> {
        let mut d = SamplerDescriptor::new();
        d.min_filter = SamplerMinMagFilter::try_from(r.u32()).map_err(err("min filter"))?;
        d.mag_filter = SamplerMinMagFilter::try_from(r.u32()).map_err(err("mag filter"))?;
        d.mip_filter = SamplerMipFilter::try_from(r.u32()).map_err(err("mip filter"))?;
        d.s_address_mode = SamplerAddressMode::try_from(r.u32()).map_err(err("s address"))?;
        d.t_address_mode = SamplerAddressMode::try_from(r.u32()).map_err(err("t address"))?;
        d.r_address_mode = SamplerAddressMode::try_from(r.u32()).map_err(err("r address"))?;
        d.border_color = SamplerBorderColor::try_from(r.u32()).map_err(err("border colour"))?;
        d.normalized_coordinates = r.u32() != 0;
        d.lod_min_clamp = r.f32();
        d.lod_max_clamp = r.f32();
        d.lod_average = r.u32() != 0;
        d.max_anisotropy = r.u32().max(1);
        d.compare_function = CompareFunction::try_from(r.u32()).map_err(err("compare function"))?;
        if r.short {
            return Err("truncated SAMPLER_NEW".into());
        }
        let key: SamplerKey = std::array::from_fn(|i| u32::from_le_bytes(r.b[8 + 4 * i..12 + 4 * i].try_into().unwrap()));
        let made = take_sampler(key, |index| self.device.new_sampler_state(&d, index).map_err(|e| format!("new_sampler_state: {e}")));
        crate::bufstate::indices(made.is_err());
        let s = made.map_err(|e| format!("{e} ({})", index_use()))?;
        let rid = s.gpu_resource_id().to_bits();
        self.objs.insert(id, Obj::Sampler(s));
        if let Some(old) = self.sampler_keys.insert(id, key) {
            give_sampler(&old);
        }
        Ok(rid)
    }

    /// Notes the index object `id` holds now (an earlier one of the same id goes back).
    fn hold_index(&mut self, id: u64, class: IndexClass, index: Option<u32>) {
        let old = match index {
            Some(i) => self.idx.insert(id, (class, i)),
            None => self.idx.remove(&id),
        };
        if let Some((c, i)) = old {
            release_index(c, i);
        }
    }

    /// Makes a texture through `make` with an index taken where shaders reach a texture of `pf` and `usage`; the
    /// index goes back if the make fails.
    fn indexed<T>(&mut self, id: u64, pf: PixelFormat, usage: TextureUsage, make: impl FnOnce(&Self, Option<u32>) -> Res<T>) -> Res<T> {
        let index = if texture_reached(pf, usage) { Some(take_index(IndexClass::Texture)?) } else { None };
        match make(self, index) {
            Ok(t) => {
                self.hold_index(id, IndexClass::Texture, index);
                Ok(t)
            }
            Err(e) => {
                if let Some(i) = index {
                    release_index(IndexClass::Texture, i);
                }
                Err(e)
            }
        }
    }

    fn tex_new(&mut self, id: u64, r: &mut Rd) -> Res<u64> {
        let desc = Self::texdesc(r)?;
        let t = self.indexed(id, desc.pixel_format, desc.usage, |s, i| s.device.new_texture(&desc, i).map_err(err("new_texture")))?;
        if self.log {
            eprintln!(
                "mtlvk: texture {id:#x}: {:?} {}x{}x{} mips {} usage {:?} sample count {}",
                desc.pixel_format, desc.width, desc.height, desc.depth, desc.mipmap_level_count, desc.usage, desc.sample_count
            );
        }
        let k = if desc.storage_mode == StorageMode::Private { Kind::TexPrivate } else { Kind::TexShared };
        self.kinds.insert(id, (k, tex_bytes(&desc)));
        let rid = t.gpu_resource_id().to_bits();
        self.objs.insert(id, Obj::Tex(t));
        Ok(rid)
    }

    /// A texture over a buffer's bytes: an IOSurface plane (the surface's memfd pages, imported as the buffer) or
    /// `newTextureWithDescriptor:offset:bytesPerRow:`.
    fn tex_new_buf(&mut self, id: u64, buf: u64, r: &mut Rd) -> Res<u64> {
        let desc = Self::texdesc(r)?;
        let (offset, bpr, iosurface, planar) = (r.u64(), r.u64(), r.u32(), r.u32());
        let b = self.buf(buf)?.clone();
        // The old runtime's IOSurface plane (IoSurfacePlane) is a texture over the buffer here: the new runtime takes a
        // texture over a buffer in place where the device's linear image fits, and otherwise copies the bytes into an
        // image of its own and back (over a host-memory import, always: over_copies_host_memory).
        let _ = planar;
        if self.log {
            eprintln!(
                "mtlvk: texture {id:#x} over buffer {buf:#x} (+{offset}, row {bpr}{}): {:?} {}x{} usage {:?}",
                if iosurface != 0 { ", IOSurface" } else { "" },
                desc.pixel_format,
                desc.width,
                desc.height,
                desc.usage
            );
        }
        // x86Sim: a large IOSurface render target is drawn in a device-local texture and its texels copied to the
        // surface's buffer once, at the end of each command buffer that wrote it. The runtime's own copy form of a
        // texture over a host import copies the whole surface in before every submission that uses it as well.
        // A sampled-only one (host-written) only where mtlvk can read the surface's bytes to see them change: a
        // mirror, or an import by address (a udmabuf import has no `contents`, and its texture would never be
        // refreshed); and only with ShaderRead usage (an Unknown-usage texture may be drawn into or written).
        let host_readable = self.mirrors.contains_key(&buf) || b.contents().is_some();
        if self.vram_targets
            && iosurface != 0
            && planar == 0
            && (desc.usage.contains(TextureUsage::RENDER_TARGET)
                || (!desc.usage.contains(TextureUsage::SHADER_WRITE) && desc.usage.contains(TextureUsage::SHADER_READ) && host_readable))
            && desc.texture_type == TextureType::Type2D
            && desc.mipmap_level_count == 1
            && desc.sample_count == 1
            && desc.array_length == 1
            && desc.width as u64 * desc.height as u64 >= *VRAM_MIN_PIXELS
        {
            let key = self.buf_keys.get(&buf).map(|k| (k.0, k.1, k.2 + offset, bpr, desc.width as u64, desc.height as u64, desc.pixel_format.as_raw()));
            let shared = key.and_then(|k| self.shared_vram.get(&k).cloned());
            let vram = match shared {
                // a sampled surface's VRAM texture has no RenderTarget usage, and the runtime refuses a pass that
                // draws into it: a render target over that surface draws into the surface itself, which the sampled
                // texture's refresh then sees
                Some(v) if desc.usage.contains(TextureUsage::RENDER_TARGET) && !v.descriptor().usage.contains(TextureUsage::RENDER_TARGET) => {
                    Err("the surface's VRAM texture is a sampled one, made without RenderTarget usage".to_string())
                }
                Some(v) => {
                    // the VRAM texture's own index stays with the proxy that made it; this one needs none of its own
                    Ok(v)
                }
                None => {
                    // x86Sim (issue #197): every texture over the surface shares this one, whichever was made first.
                    // An app's drawable is a render target only; one made over the same surface later may be
                    // sampled, and the runtime refuses a draw that samples a texture made without ShaderRead.
                    let mut d2 = desc;
                    d2.storage_mode = StorageMode::Private;
                    d2.usage = desc.usage | TextureUsage::SHADER_READ;
                    let (w, h) = (desc.width, desc.height);
                    self.indexed(id, desc.pixel_format, d2.usage, |s, i| {
                        let v = s.device.new_texture(&d2, i).map_err(err("new_texture"))?;
                        let layout = BufferLayout { offset, bytes_per_row: bpr, bytes_per_image: bpr * h as u64 };
                        s.helper_blit(|e| e.copy_from_buffer(&b, layout, [w, h, 1], &v, place(0, 0, [0; 3])))?;
                        Ok(v)
                    })
                }
            };
            match vram {
                Ok(v) => {
                    if let Some(k) = key {
                        self.shared_vram.insert(k, v.clone());
                        self.proxy_keys.insert(id, k);
                    }
                    let host_written = !desc.usage.contains(TextureUsage::RENDER_TARGET);
                    // noted once the proxy exists, and dropped with the surface's VRAM texture (OBJ_DEL): a key left
                    // behind would match a later surface at the same memfd offset, whose changes would go unseen
                    if let (Some(k), false) = (key, host_written) {
                        self.drawn.insert(k);
                    }
                    if self.log {
                        eprintln!(
                            "mtlvk: texture {id:#x}: {}",
                            if host_written { "kept in VRAM, refreshed from the surface when its bytes change" } else { "drawn in VRAM, copied to the surface after each command buffer" }
                        );
                    }
                    self.proxies.insert(id, Proxy { buf: b, buf_id: buf, offset, bpr, host_written, hash: Cell::new(None), changes: Cell::new(0), volatile: Cell::new(0) });
                    let rid = v.gpu_resource_id().to_bits();
                    self.objs.insert(id, Obj::Tex(v));
                    self.kinds.insert(id, (Kind::TexProxy, 0));
                    return Ok(rid);
                }
                Err(e) => eprintln!("mtlvk: texture {id:#x}: no VRAM proxy ({e}); drawing into the surface"),
            }
        }
        // with MTLVK_TIMING (or MTLVK_LOG) only: a video's frames or a layer's surfaces can make one of these per
        // frame, and mtlvk's log is kept for the life of the helper
        if (*TIMING || self.log) && desc.width as u64 * desc.height as u64 >= *VRAM_MIN_PIXELS {
            eprintln!(
                "mtlvk: texture {id:#x} over buffer {buf:#x}{}: {:?} {}x{} usage {:?}, in the runtime's copy form",
                if iosurface != 0 { " (IOSurface)" } else { "" },
                desc.pixel_format,
                desc.width,
                desc.height,
                desc.usage
            );
        }
        let t = self.indexed(id, desc.pixel_format, desc.usage, |_, i| b.new_texture(&desc, i, offset, bpr).map_err(err("buffer new_texture")))?;
        let rid = t.gpu_resource_id().to_bits();
        self.objs.insert(id, Obj::Tex(t));
        self.kinds.insert(id, (Kind::TexOverBuf, 0));
        self.over.insert(id, buf);
        Ok(rid)
    }

    /// x86Sim: newTextureViewWithPixelFormat:[textureType:levels:slices:[swizzle:]]
    fn tex_view(&mut self, id: u64, parent: u64, r: &mut Rd) -> Res<u64> {
        let (pf, ttype) = (r.u32(), r.u32());
        let (l0, ln, s0, sn) = (r.u64(), r.u64(), r.u64(), r.u64());
        let (has_swizzle, sw) = (r.u32(), r.u32());
        let t = match self.objs.get(&parent) {
            Some(Obj::Tex(t)) => t.clone(),
            _ => return Err(format!("no texture {parent:#x}")),
        };
        let root = *self.proxy_views.get(&parent).unwrap_or(&parent);
        if self.proxies.contains_key(&root) {
            self.proxy_views.insert(id, root);
        }
        if let Some(&buf) = self.over.get(&parent) {
            self.over.insert(id, buf);
        }
        let pf = PixelFormat::try_from(pf).map_err(err("pixel format"))?;
        let tt = TextureType::try_from(ttype).map_err(err("texture type"))?;
        let (levels, slices) = (l0 as u32..(l0 + ln) as u32, s0 as u32..(s0 + sn) as u32);
        let swz = if has_swizzle != 0 { Some(swizzle_channels(sw)?) } else { None };
        let usage = t.descriptor().usage;
        let v = self.indexed(id, pf, usage, |_, i| match swz {
            Some(swz) => t.new_texture_view_with_swizzle(pf, tt, levels, slices, swz, i).map_err(err("new_texture_view_with_swizzle")),
            None => t.new_texture_view(pf, tt, levels, slices, i).map_err(err("new_texture_view")),
        })?;
        if self.log {
            eprintln!("mtlvk: texture view {id:#x} of {parent:#x}: {pf:?} {tt:?} levels {l0}+{ln} slices {s0}+{sn}");
        }
        let rid = v.gpu_resource_id().to_bits();
        self.objs.insert(id, Obj::Tex(v));
        self.kinds.insert(id, (Kind::TexView, 0));
        Ok(rid)
    }

    fn texdesc(r: &mut Rd) -> Res<TextureDescriptor> {
        let (ttype, pf) = (r.u32(), r.u32());
        let (w, h, d) = (r.u64(), r.u64(), r.u64());
        let (mips, samples) = (r.u32(), r.u32());
        let array = r.u64();
        let mut options = r.u64();
        let usage = r.u64();
        let swizzle = r.u32();
        let _allow_opt = r.u32();
        if (options >> 4) & 0xf == 3 {
            // memoryless: no tile memory here
            options = (options & !0xf0) | 0x20;
        }
        let pf = PixelFormat::try_from(pf).map_err(err("pixel format"))?;
        let tt = TextureType::try_from(ttype).map_err(err("texture type"))?;
        let mut desc = TextureDescriptor::new(tt, pf, w.max(1) as u32, h.max(1) as u32);
        desc.depth = d.max(1) as u32;
        desc.mipmap_level_count = mips.max(1);
        desc.sample_count = samples.max(1);
        desc.array_length = array.max(1) as u32;
        desc.usage = TextureUsage::try_from(usage as u32).map_err(err("usage"))?;
        // x86Sim (issue #197): the descriptor's swizzle. Metal defines one for a texture shaders only read, and the
        // runtime refuses it with any other usage (no usage is every usage): there it stays unread, as it always
        // was here.
        if !desc.usage.is_empty() && !desc.usage.intersects(TextureUsage::SHADER_WRITE | TextureUsage::RENDER_TARGET) {
            desc.swizzle = swizzle_channels(swizzle)?;
        }
        // Managed textures are Shared here: the runtime's Managed texture names bytes of the consumer's, which
        // metalhostd does not hand over (its replaceRegion goes through TEX_REPLACE)
        desc.storage_mode = match (options >> 4) & 0xf {
            2 => StorageMode::Private,
            _ => StorageMode::Shared,
        };
        Ok(desc)
    }

    /// x86Sim: write a refused pipeline's libraries and descriptor to var/metal/failed/<id>-*.
    fn dump_failed(&self, id: u64, funcs: &[(&str, u64)], text: &str) {
        let dir = std::env::var("MTLVK_FAILED_DIR").unwrap_or_else(|_| "var/metal/failed".into());
        let _ = std::fs::create_dir_all(&dir);
        let mut t = String::from(text);
        for (stage, f) in funcs {
            if let Some((lib, name)) = self.func_src.get(f) {
                if let Some(b) = self.lib_bytes.get(lib) {
                    let _ = std::fs::write(format!("{dir}/{id:x}-{stage}.metallib"), b);
                }
                t += &format!("{stage}: {name}\n");
            }
        }
        let _ = std::fs::write(format!("{dir}/{id:x}.txt"), t);
    }

    fn rps_new(&mut self, id: u64, r: &mut Rd) -> Res<()> {
        let (vf, ff) = (r.u64(), r.u64());
        let fname = |f: u64| self.func_src.get(&f).map_or("?", |(_, n)| n.as_str()).to_owned();
        let names = if ff == 0 { fname(vf) } else { format!("{}/{}", fname(vf), fname(ff)) };
        self.pso_names.insert(id, names);
        let mut desc = RenderPipelineDescriptor::new(StageSource::Function(self.func(vf)?.clone()));
        if ff != 0 {
            desc.fragment = Some(StageSource::Function(self.func(ff)?.clone()));
        }
        let mut formats = Vec::new();
        for i in 0..8 {
            let v: Vec<u32> = (0..10).map(|_| r.u32()).collect();
            if v[0] == 0 {
                continue;
            }
            let pf = PixelFormat::try_from(v[0]).map_err(err("color format"))?;
            let mut a = ColorAttachmentDescriptor::new(pf);
            a.blending_enabled = v[1] != 0;
            a.source_rgb_blend_factor = BlendFactor::try_from(v[2]).map_err(err("blend factor"))?;
            a.destination_rgb_blend_factor = BlendFactor::try_from(v[3]).map_err(err("blend factor"))?;
            a.rgb_blend_operation = BlendOperation::try_from(v[4]).map_err(err("blend op"))?;
            a.source_alpha_blend_factor = BlendFactor::try_from(v[5]).map_err(err("blend factor"))?;
            a.destination_alpha_blend_factor = BlendFactor::try_from(v[6]).map_err(err("blend factor"))?;
            a.alpha_blend_operation = BlendOperation::try_from(v[7]).map_err(err("blend op"))?;
            a.write_mask = ColorWriteMask::try_from(v[8]).map_err(err("write mask"))?;
            // TEST (Platforms 2): RealityKit's fsOcclusion writes no color (only a sample mask): Apple GPUs keep the
            // attachment, Vulkan leaves it undefined (NVIDIA: opaque black over visionOS's whole UI layer)
            if (ff == 0 || self.func_src.get(&ff).is_some_and(|(_, n)| n == "fsOcclusion" || n == "fragmentShaderClearAll")) && KNOBS.occlusion_hack {
                a.write_mask = ColorWriteMask::try_from(0u32).map_err(err("write mask"))?;
            }
            formats.push(format!("{i}:{pf:?}{}", if a.blending_enabled { "+blend" } else { "" }));
            desc.color_attachments[i] = Some(a);
        }
        let (df, sf, samples, a2c, a2o, raster) = (r.u32(), r.u32(), r.u32(), r.u32(), r.u32(), r.u32());
        let (topo, has_vd, nl, na) = (r.u32(), r.u32(), r.u32(), r.u32());
        if df != 0 {
            desc.depth_format = Some(PixelFormat::try_from(df).map_err(err("depth format"))?);
        }
        if sf != 0 {
            desc.stencil_format = Some(PixelFormat::try_from(sf).map_err(err("stencil format"))?);
        }
        desc.raster_sample_count = samples.max(1);
        desc.alpha_to_coverage = a2c != 0;
        desc.alpha_to_one = a2o != 0;
        desc.rasterization_enabled = raster != 0;
        desc.input_primitive_topology = PrimitiveTopologyClass::try_from(topo).map_err(err("topology"))?;
        if has_vd != 0 {
            let mut vd = VertexDescriptor::new();
            for _ in 0..nl {
                let (index, stride, step, rate) = (r.u32(), r.u32(), r.u32(), r.u32());
                let mut l = VertexBufferLayoutDescriptor::new(Some(stride));
                l.step_function = VertexStepFunction::try_from(step).map_err(err("step function"))?;
                l.step_rate = rate;
                vd.layouts.insert(index, l);
            }
            for _ in 0..na {
                let (index, format, offset, bi) = (r.u32(), r.u32(), r.u32(), r.u32());
                let f = VertexFormat::try_from(format).map_err(err("vertex format"))?;
                vd.attributes.insert(index, VertexAttributeDescriptor::new(f, offset, bi));
            }
            desc.vertex_descriptor = Some(vd);
        }
        if r.short {
            return Err("truncated RPS_NEW".into());
        }
        let t0 = std::time::Instant::now();
        let p = match self.device.new_render_pipeline_state(&desc, sampler_ids) {
            Ok(p) => p,
            Err(e) => {
                self.dump_failed(id, &[("vert", vf), ("frag", ff)], &format!("{e}\ncolors [{}] depth {df} stencil {sf} samples {samples}\n", formats.join(" ")));
                return Err(format!("new_render_pipeline_state: {e}"));
            }
        };
        if self.log || KNOBS.log_passes {
            let name = |f: u64| self.func_src.get(&f).map(|(_, n)| n.clone()).unwrap_or_default();
            PIPE_NAMES.with(|m| m.borrow_mut().insert(id, name(ff)));
            // A fragment function that reads a colour attachment: the runtime notes it on every fetch, ordered within a
            // draw or not (the form the startup line names, and Metrics::split_draw_primitives / unordered_fetch_draws).
            let fetch = p.precision_notes().contains(&metal2vulkan::pipeline::PrecisionNote::UnorderedFetchWithinDraw);
            eprintln!(
                "mtlvk: render pipeline {id:#x} {}/{}: colors [{}] depth {df} stencil {sf} samples {samples} ({:.1} ms){}",
                name(vf),
                name(ff),
                formats.join(" "),
                t0.elapsed().as_secs_f64() * 1e3,
                if fetch { " framebuffer fetch" } else { "" }
            );
        }
        // a function that does not decode has failed above; a shape not told only keeps its draws
        if let Ok(Some(shape)) = desc.opaque_shape(&metal2vulkan::Budget::standard()) {
            self.shapes.insert(id, shape);
        }
        finish_later(Finish::Render(p.clone()));
        self.objs.insert(id, Obj::Rps(p));
        Ok(())
    }

    fn dss_new(&mut self, id: u64, r: &mut Rd) -> Res<()> {
        let mut d = DepthStencilDescriptor::default();
        d.depth_compare_function = CompareFunction::try_from(r.u32()).map_err(err("depth compare"))?;
        d.depth_write_enabled = r.u32() != 0;
        let face = |r: &mut Rd| -> Res<StencilDescriptor> {
            let v: Vec<u32> = (0..8).map(|_| r.u32()).collect();
            let mut s = StencilDescriptor::default();
            if v[0] != 0 {
                s.stencil_compare_function = CompareFunction::try_from(v[1]).map_err(err("stencil compare"))?;
                s.stencil_failure_operation = StencilOperation::try_from(v[2]).map_err(err("stencil op"))?;
                s.depth_failure_operation = StencilOperation::try_from(v[3]).map_err(err("stencil op"))?;
                s.depth_stencil_pass_operation = StencilOperation::try_from(v[4]).map_err(err("stencil op"))?;
                s.read_mask = v[5];
                s.write_mask = v[6];
            }
            Ok(s)
        };
        d.front_face_stencil = face(r)?;
        d.back_face_stencil = face(r)?;
        let s = self.device.new_depth_stencil_state(&d);
        self.objs.insert(id, Obj::Dss(s));
        Ok(())
    }

    fn region(r: &mut Rd) -> Region {
        let (x, y, z, w, h, d) = (r.u64(), r.u64(), r.u64(), r.u64(), r.u64(), r.u64());
        Region { origin: origin3(x, y, z), size: origin3(w, h, d) }
    }

    /// Runs one blit on the helper queue and waits (CPU-side texture access to non-shared storage).
    fn helper_blit(&self, f: impl FnOnce(&mut BlitCommandEncoder) -> Result<(), metal2vulkan_runtime::Error>) -> Res<()> {
        let cb = self.helper.command_buffer().map_err(err("command buffer"))?;
        let mut enc = cb.blit_command_encoder().map_err(err("blit encoder"))?;
        let r = f(&mut enc).map_err(err("blit"));
        enc.end_encoding();
        r?;
        cb.commit().map_err(err("commit"))?;
        cb.wait_until_completed().map_err(err("wait"))?;
        Ok(())
    }

    fn tex_replace(&mut self, r: &mut Rd) -> Res<()> {
        let id = r.u64();
        let region = Self::region(r);
        let (level, slice) = (r.u32(), r.u32());
        let (bpr, bpi, len) = (r.u64(), r.u64(), r.u64());
        let data = r.bytes(len as usize);
        self.mark(id);
        let t = self.tex(id)?.clone();
        if let Some(dir) = &KNOBS.dump_replace {
            let n = format!("{}/{id:x}-f{}-{}x{}-bpr{bpr}-l{level}.raw", dir.to_string_lossy(), t.descriptor().pixel_format.as_raw(), region.size[0], region.size[1]);
            let _ = std::fs::write(n, data);
        }
        match t.replace_region(region, level, slice, HostBytes::from(data), bpr, bpi) {
            Ok(()) => Ok(()),
            Err(e) => {
                if self.log {
                    eprintln!("mtlvk: replace_region direct: {e}; staging");
                }
                let staging = own_buffer(&self.device, data.len() as u64)?;
                if let Some(c) = staging.contents() {
                    // SAFETY: the staging buffer holds data.len() bytes.
                    unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), c.as_ptr(), data.len()) };
                }
                let bpi = if bpi == 0 { bpr * region.size[1] as u64 } else { bpi };
                let layout = BufferLayout { offset: 0, bytes_per_row: bpr, bytes_per_image: bpi };
                self.helper_blit(|enc| enc.copy_from_buffer(&staging, layout, region.size, &t, place(slice as u64, level as u64, region.origin)))
            }
        }
    }

    fn tex_getbytes(&mut self, r: &mut Rd) -> Res<Vec<u8>> {
        let id = r.u64();
        let region = Self::region(r);
        let (level, slice) = (r.u32(), r.u32());
        let (bpr, bpi, len) = (r.u64(), r.u64(), r.u64());
        let t = self.tex(id)?.clone();
        // x86Sim: a host-written proxy holds its surface as of its last refresh, and the guest's CPU may have written
        // the surface since: getBytes reads what the surface holds now
        let root = *self.proxy_views.get(&id).unwrap_or(&id);
        if let Some(p) = self.proxies.get(&root).filter(|p| p.host_written && !self.proxy_keys.get(&root).is_some_and(|k| self.drawn.contains(k))) {
            if let Some(m) = self.mirrors.get(&p.buf_id) {
                m.to_gpu();
            }
            let v = self.tex(root)?;
            let (w, h) = (v.descriptor().width, v.descriptor().height);
            let layout = BufferLayout { offset: p.offset, bytes_per_row: p.bpr, bytes_per_image: p.bpr * h as u64 };
            self.helper_blit(|e| e.copy_from_buffer(&p.buf, layout, [w, h, 1], v, place(0, 0, [0; 3])))?;
        }
        let mut out = vec![0u8; len as usize];
        match t.get_bytes(&mut out, bpr, bpi, region, level, slice) {
            Ok(()) => Ok(out),
            Err(e) => {
                if self.log {
                    eprintln!("mtlvk: get_bytes direct: {e}; staging");
                }
                let bpi = if bpi == 0 { bpr * region.size[1] as u64 } else { bpi };
                let staging = own_buffer(&self.device, len)?;
                let layout = BufferLayout { offset: 0, bytes_per_row: bpr, bytes_per_image: bpi };
                self.helper_blit(|enc| enc.copy_from_texture_to_buffer(&t, place(slice as u64, level as u64, region.origin), region.size, &staging, layout))?;
                let c = staging.contents().ok_or("staging has no contents")?;
                // SAFETY: len bytes of the staging buffer.
                out.copy_from_slice(unsafe { std::slice::from_raw_parts(c.as_ptr(), len as usize) });
                Ok(out)
            }
        }
    }

    fn cb_commit(&mut self, queue: u64, id: u64, r: &mut Rd) -> Res<()> {
        let q = match self.objs.get(&queue) {
            Some(Obj::Queue(q)) => q.clone(),
            _ => return Err(format!("no queue {queue:#x}")),
        };
        let t_recv = std::time::Instant::now();
        self.touched.borrow_mut().clear();
        self.read_proxies.borrow_mut().clear();
        let count = r.u32();
        r.u32();
        let cb: CommandBuffer = q.command_buffer().map_err(err("command buffer"))?;
        let mut enc = Enc::None;
        // x86Sim: diagnostics, MTLVK_DUMP_PASSES=<dir>: every render pass's colour attachments are copied out
        // after the pass (in this command buffer) and written to <dir> when it completes (MTLVK_DUMP_MAX command
        // buffers with render passes, default 60)
        let dump_dir = KNOBS.dump_dir.as_deref();
        let mut dump_targets: Vec<(Texture, u64)> = Vec::new();
        let mut dumps: Vec<(String, Buffer)> = Vec::new();
        let mut npass = 0u32;
        let mut sum = crate::hang::Summary::default();
        // of the pass being encoded: which of its draws nobody sees, and the number of the next
        let (mut hidden, mut draw): (Vec<bool>, usize) = (Vec::new(), 0);
        for _ in 0..count {
            let (kind, size) = (r.u32(), r.u32());
            let body = r.bytes(size as usize);
            if r.short {
                return Err("truncated command".into());
            }
            self.summarize(&mut sum, kind, body);
            let mut c = Rd::new(body);
            if self.log {
                eprintln!("mtlvk: cb {id:#x}: command {kind} ({size} bytes)");
            }
            match kind {
                C_COPY_BB | C_COPY_BT | C_COPY_TB | C_COPY_TT | C_FILL | C_MIPMAPS => {
                    if !matches!(enc, Enc::Blit(_)) {
                        enc.end()?;
                        enc = Enc::Blit(Box::new(cb.blit_command_encoder().map_err(err("blit encoder"))?));
                    }
                    let Enc::Blit(enc) = &mut enc else { unreachable!() };
                    self.blit_command(enc, kind, &mut c)?;
                }
                C_CS_BEGIN => {
                    enc.end()?;
                    let dt = if c.u32() == 1 { DispatchType::Concurrent } else { DispatchType::Serial };
                    self.skip_draws.set(false);
                    let mut ce = cb.compute_command_encoder(dt).map_err(err("compute encoder"))?;
                    // x86Sim: Apple's simulator fetches a [[stage_in]] kernel's elements on an encoder that never
                    // set a stage-in region (origin 0, nothing clamped); the runtime wants one set
                    ce.set_stage_in_region(Region { origin: [0; 3], size: [0; 3] });
                    enc = Enc::Compute(Box::new(ce));
                }
                C_CS_END => {
                    enc.end()?;
                    // x86Sim: MTLVK_DUMP_PASSES also dumps the textures a compute encoder bound (every level)
                    if let Some(dir) = dump_dir.filter(|_| KNOBS.dump_compute && !dump_targets.is_empty() && DUMPED.load(std::sync::atomic::Ordering::Relaxed) < 400) {
                        let ts = std::mem::take(&mut dump_targets);
                        for (t, _) in ts {
                            for l in 0..t.descriptor().mipmap_level_count as u64 {
                                dump_targets.push((t.clone(), l));
                            }
                        }
                        self.dump_now(&cb, &mut dump_targets, &mut dumps, dir, id, npass, "cs")?;
                        npass += 1;
                    }
                    dump_targets.clear();
                }
                // Every compute encoder command (C_CS_END, matched above, ends one); a new one is numbered
                // after the last, so this range takes it (C_CS_STAGE_IN_REGION was left out of a list here
                // once, and every command buffer that set a stage-in region failed as "unknown command 23").
                C_CS_PIPELINE..=C_CS_LAST => {
                    if KNOBS.dump_compute {
                        self.dump_compute_command(id, kind, body, &mut dump_targets);
                    }
                    let Enc::Compute(ce) = &mut enc else {
                        return Err(format!("compute command {kind} outside a compute encoder"));
                    };
                    self.compute_command(ce, kind, &mut c).map_err(|e| format!("compute command {kind}: {e}"))?;
                }
                C_RENDER_PASS => {
                    enc.end()?;
                    (hidden, draw) = (self.hidden_draws(body, Rd { ..*r }), 0);
                    let pass = self.pass(&mut c)?;
                    let resolves = pass.color_attachments.iter().any(|a| a.resolve_texture.is_some());
                    let wanted =
                        KNOBS.dump_ids.as_ref().is_none_or(|ids| LAST_PASS_IDS.with(|v| v.borrow().iter().any(|t| ids.contains(t)))) && (!KNOBS.dump_resolves || resolves) && KNOBS.dump_started();
                    if dump_dir.is_some() && wanted {
                        dump_targets = pass
                            .color_attachments
                            .iter()
                            .filter_map(|a| match &a.resolve_texture {
                                Some(r) => Some((r.clone(), a.resolve_level as u64)),
                                None => a.texture.clone().map(|t| (t, a.level as u64)),
                            })
                            .collect();
                    }
                    self.skip_draws.set(false);
                    SKIP_PASS_RESOLVES.with(|c| c.set(resolves));
                    SKIP_PASS.with(|c| c.set(KNOBS.skip_resolve_draws && resolves));
                    enc = Enc::Render(Box::new(cb.render_command_encoder(&pass).map_err(err("render encoder"))?));
                }
                C_RE_END => {
                    enc.end()?;
                    SAMPLED_MATCH.with(|c| c.set(false));
                    let sampled: Vec<(Texture, u64)> = SAMPLED.with(|v| v.borrow_mut().drain(..).collect());
                    if !sampled.is_empty() && dump_dir.is_some() && KNOBS.dump_started() {
                        dump_targets.extend(sampled);
                    }
                    if let Some(dir) = dump_dir {
                        if DUMPED.load(std::sync::atomic::Ordering::Relaxed) < KNOBS.dump_max && !dump_targets.is_empty() {
                            self.dump_now(&cb, &mut dump_targets, &mut dumps, dir, id, npass, "p")?;
                        }
                        npass += 1;
                    }
                }
                // Every render encoder command (C_RE_END, matched above, ends one), as the compute range.
                C_RE_PIPELINE..=C_RE_LAST => {
                    let Enc::Render(re) = &mut enc else {
                        return Err(format!("render command {kind} outside a render encoder"));
                    };
                    if matches!(kind, C_RE_DRAW | C_RE_DRAW_INDEXED | C_RE_DRAW_INDIRECT | C_RE_DRAW_INDEXED_INDIRECT) {
                        draw += 1;
                        if hidden.get(draw - 1) == Some(&true) {
                            continue;
                        }
                    }
                    self.render_command(re, kind, &mut c).map_err(|e| format!("render command {kind}: {e}"))?;
                }
                C_SIGNAL | C_WAIT => {
                    enc.end()?;
                    let (e, v) = (c.u64(), c.u64());
                    let ev = self.event(e)?;
                    if kind == C_SIGNAL {
                        cb.encode_signal_event(ev.as_event(), v).map_err(err("signal"))?;
                    } else {
                        cb.encode_wait_for_event(ev.as_event(), v).map_err(err("wait"))?;
                    }
                }
                // x86Sim: what the command buffer reaches without naming it (anywhere in it: the mirrors are copied
                // once, around the whole command buffer). Sent only to an mtlvk whose HELLO offered FEATURE_TOUCH.
                C_TOUCH => {
                    let n = c.u32();
                    c.u32();
                    for _ in 0..n {
                        self.touch(c.u64());
                    }
                    if c.short {
                        return Err("truncated touch list".into());
                    }
                }
                k => return Err(format!("unknown command {k}")),
            }
        }
        enc.end()?;
        let written = std::mem::take(&mut *self.written.borrow_mut());
        let mut copied_back: Vec<u64> = Vec::new();
        if !written.is_empty() {
            sum.proxy_copies = written.len();
            let mut be = cb.blit_command_encoder().map_err(err("blit encoder"))?;
            let mut r = Ok(());
            for id in written {
                if let (Some(p), Ok(v)) = (self.proxies.get(&id), self.tex(id)) {
                    copied_back.push(p.buf_id);
                    let (w, h) = (v.descriptor().width, v.descriptor().height);
                    let layout = BufferLayout { offset: p.offset, bytes_per_row: p.bpr, bytes_per_image: p.bpr * h as u64 };
                    let (at, size) = (place(0, 0, [0; 3]), [w, h, 1]);
                    let copy = if self.kernel_copies { be.copy_texels_to_buffer(v, at, size, &p.buf, layout) } else { be.copy_from_texture_to_buffer(v, at, size, &p.buf, layout) };
                    r = r.and(copy.map_err(err("copy back")));
                }
            }
            be.end_encoding();
            r?;
        }
        // x86Sim: a host-written surface the commands read is refreshed into its VRAM texture when its bytes changed
        // since the last refresh (the runtime's copy form copied every such texture in before every submission)
        let t_up = std::time::Instant::now();
        let mut refresh: Vec<u64> = Vec::new();
        let mut unchanged = 0u32;
        let read = std::mem::take(&mut *self.read_proxies.borrow_mut());
        for id in read {
            let (Some(p), Ok(v)) = (self.proxies.get(&id), self.tex(id)) else { continue };
            if self.proxy_keys.get(&id).is_some_and(|k| self.drawn.contains(k)) {
                continue;
            }
            let (base, len) = match self.mirrors.get(&p.buf_id) {
                Some(m) => (m.ptr as *const u8, m.len),
                None => match p.buf.contents() {
                    Some(c) => (c.as_ptr() as *const u8, p.buf.length() as usize),
                    None => continue,
                },
            };
            let span = (p.bpr * v.descriptor().height as u64) as usize;
            let (Some(start), Some(end)) = (len.checked_sub(p.offset as usize), (p.offset as usize).checked_add(span)) else { continue };
            if end > len || start == 0 {
                continue;
            }
            let changed = if p.volatile.get() > 0 {
                p.volatile.set(p.volatile.get() - 1);
                true
            } else {
                // SAFETY: the plane's bytes, inside the guest's live mapping of the surface.
                let hash = bytes_hash(unsafe { std::slice::from_raw_parts(base.add(p.offset as usize), span) });
                let changed = p.hash.get() != Some(hash);
                p.hash.set(Some(hash));
                p.changes.set(if changed { p.changes.get() + 1 } else { 0 });
                if p.changes.get() >= 4 {
                    // changing every frame: refresh without a look for a while, then check again
                    p.volatile.set(120);
                    p.changes.set(0);
                }
                changed
            };
            if changed {
                self.touched.borrow_mut().insert(p.buf_id);
                refresh.push(id);
            } else {
                unchanged += 1;
            }
        }
        let touched = std::mem::take(&mut *self.touched.borrow_mut());
        // every mirror for an older client or MTLVK_MIRROR_ALL=1 (both ways), else those the command buffer reaches
        let mirrors: Vec<Mirror> = if self.mirror_all() {
            self.mirrors.values().cloned().collect()
        } else {
            touched.iter().filter_map(|id| self.mirrors.get(id).cloned()).collect()
        };
        for m in &mirrors {
            m.to_gpu();
        }
        for id in &refresh {
            if let (Some(p), Ok(v)) = (self.proxies.get(id), self.tex(*id)) {
                let (w, h) = (v.descriptor().width, v.descriptor().height);
                let layout = BufferLayout { offset: p.offset, bytes_per_row: p.bpr, bytes_per_image: p.bpr * h as u64 };
                if let Err(e) = self.helper_blit(|e| e.copy_from_buffer(&p.buf, layout, [w, h, 1], v, place(0, 0, [0; 3]))) {
                    eprintln!("mtlvk: texture {id:#x}: refresh from its surface failed ({e})");
                }
            }
        }
        let up_mb = mirrors.iter().map(|m| m.len).sum::<usize>() as f64 / 1048576.0;
        let up_ms = t_up.elapsed().as_secs_f64() * 1000.0;
        let down: std::collections::HashSet<u64> = touched.iter().chain(copied_back.iter()).copied().collect();
        let mirrors_down: Vec<Mirror> = if self.mirror_all() { mirrors.clone() } else { down.iter().filter_map(|id| self.mirrors.get(id).cloned()).collect() };
        let down_mb = mirrors_down.iter().map(|m| m.len).sum::<usize>() as f64 / 1048576.0;
        if !dumps.is_empty() {
            DUMPED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        let desc = TIMING_CB.then(|| {
            let largest = sum.targets.iter().max_by_key(|t| t.0 as u64 * t.1 as u64).map(|t| format!("{}x{}", t.0, t.1)).unwrap_or_default();
            let mut big: Vec<String> = touched
                .iter()
                .filter_map(|id| self.mirrors.get(id).map(|m| (id, m.len)))
                .filter(|&(_, len)| len >= 1 << 20)
                .map(|(id, len)| {
                    let textures = self.over.iter().filter(|(_, b)| *b == id).count();
                    format!("{id:#x}:{:.1}MB/{textures}tex", len as f64 / 1048576.0)
                })
                .collect();
            big.sort();
            format!(
                "{} pass(es) [largest {largest}] {} draw(s) {} dispatch(es) {} blit(s) {} proxy copy(ies); surfaces refreshed {} unchanged {unchanged}; big mirrors touched [{}]{}",
                sum.passes,
                sum.draws,
                sum.dispatches,
                sum.blits,
                sum.proxy_copies,
                refresh.len(),
                big.join(" "),
                if self.mirror_all() { " (every mirror copied)" } else { "" }
            )
        });
        let tc_mono = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let tc_mono2 = tc_mono.clone();
        let out = self.out.clone();
        let t_commit = std::sync::Arc::new(std::sync::OnceLock::<std::time::Instant>::new());
        let t_commit2 = t_commit.clone();
        let token = std::sync::Arc::new(std::sync::OnceLock::<u64>::new());
        let token2 = token.clone();
        cb.add_completed_handler(move |cb: &CommandBuffer| {
            if let Some(&t) = token2.get() {
                crate::hang::done(t, matches!(cb.status(), CommandBufferStatus::Completed));
            }
            if *TIMING {
                let now = std::time::Instant::now();
                let tc = *t_commit2.get().unwrap_or(&now);
                let gpu = cb.gpu_end_time().saturating_sub(cb.gpu_start_time()) as f64 / 1e6;
                timing_add((tc - t_recv).as_secs_f64() * 1000.0, (now - tc).as_secs_f64() * 1000.0, gpu);
            }
            for (name, b) in &dumps {
                if let Some(c) = b.contents() {
                    // SAFETY: the buffer's own length.
                    let _ = std::fs::write(name, unsafe { std::slice::from_raw_parts(c.as_ptr(), b.length() as usize) });
                }
            }
            let t_down = std::time::Instant::now();
            for m in &mirrors_down {
                m.to_host();
            }
            let down_ms = t_down.elapsed().as_secs_f64() * 1000.0;
            if *TIMING {
                mirror_timing_add(up_mb, up_ms, down_mb, down_ms);
            }
            if let Some(desc) = &desc {
                let (tc, gs, ge, now) = (tc_mono2.load(std::sync::atomic::Ordering::Relaxed), cb.gpu_start_time(), cb.gpu_end_time(), mono_ns());
                let ms = |a: u64, b: u64| (b as f64 - a as f64) / 1e6;
                eprintln!(
                    "mtlvk cb {id:#x}: encode {:.1} | commit->gpu start {:.1} | gpu {:.1} | gpu end->done {:.1} | mirrors up {:.1} MB {:.1} ms down {:.1} MB {:.1} ms | {desc}",
                    (t_commit2.get().map(|t| (*t - t_recv).as_secs_f64()).unwrap_or(0.0)) * 1000.0,
                    ms(tc, gs),
                    ms(gs, ge),
                    ms(ge, now),
                    up_mb,
                    up_ms,
                    down_mb,
                    down_ms
                );
            }
            let ok = matches!(cb.status(), CommandBufferStatus::Completed);
            let mut w = Wr::default();
            w.u64(id).u32(if ok { 4 } else { 5 }).u32(if ok { 0 } else { 1 }).f64(cb.gpu_start_time() as f64 / 1e9).f64(cb.gpu_end_time() as f64 / 1e9);
            out(EV_CB_DONE, 0, w.0);
        })
        .map_err(err("completed handler"))?;
        let _ = t_commit.set(std::time::Instant::now());
        tc_mono.store(mono_ns(), std::sync::atomic::Ordering::Relaxed);
        // noted before the commit: the completed handler can run before commit() returns
        let t = crate::hang::committed(self.conn, id, sum);
        let _ = token.set(t);
        // a commit that fails runs no handler: its entry goes now
        cb.commit().inspect_err(|_| crate::hang::done(t, false)).map_err(err("commit"))?;
        Ok(())
    }

    /// x86Sim (issue #37): what one command adds to its command buffer's summary (`crate::hang`), read from the
    /// command's own bytes, apart from its decoding.
    fn summarize(&self, sum: &mut crate::hang::Summary, kind: u32, body: &[u8]) {
        let mut c = Rd::new(body);
        match kind {
            C_COPY_BB | C_COPY_BT | C_COPY_TB | C_COPY_TT | C_FILL | C_MIPMAPS => sum.blits += 1,
            C_RENDER_PASS => {
                sum.passes += 1;
                if sum.targets.len() < 6 {
                    // the first colour attachment named, or the depth one (MAX_COLOR + 1 records of 9 words + 4 f64)
                    let rec = 8 + 6 * 4 + 4 * 8 + 8 + 4 + 4;
                    let ids = (0..=MAX_COLOR).filter_map(|i| body.get(i * rec..i * rec + 8)).map(|b| u64::from_le_bytes(b.try_into().unwrap()));
                    if let Some(t) = ids.filter(|&t| t != 0).find_map(|t| self.tex(t).ok()) {
                        let d = t.descriptor();
                        sum.targets.push((d.width, d.height));
                    }
                }
            }
            C_SIGNAL | C_WAIT => {
                let (e, v) = (c.u64(), c.u64());
                if kind == C_SIGNAL {
                    sum.signals.push((e, v));
                } else if let Ok(ev) = self.event(e) {
                    sum.waits.push((e, ev.clone(), v));
                }
            }
            C_CS_PIPELINE | C_RE_PIPELINE => {
                let id = c.u64();
                sum.pipeline(self.pso_names.get(&id).map(String::as_str));
            }
            C_CS_DISPATCH => {
                let (k, _) = (c.u32(), c.u32());
                let (g, t) = ([c.u64(), c.u64(), c.u64()], [c.u64(), c.u64(), c.u64()]);
                let n = g.iter().product::<u64>().saturating_mul(if k == 0 { 1 } else { t.iter().product() });
                sum.dispatches += 1;
                sum.max_threads = sum.max_threads.max(n);
            }
            C_CS_DISPATCH_INDIRECT => sum.indirect_dispatches += 1,
            C_RE_DRAW => {
                let (_, _, count, inst) = (c.u32(), c.u32(), c.u32(), c.u32());
                sum.draws += 1;
                sum.max_draw = sum.max_draw.max(count as u64 * inst.max(1) as u64);
            }
            C_RE_DRAW_INDEXED => {
                let (_, count, _, inst) = (c.u32(), c.u32(), c.u32(), c.u32());
                sum.draws += 1;
                sum.max_draw = sum.max_draw.max(count as u64 * inst.max(1) as u64);
            }
            C_RE_DRAW_INDIRECT | C_RE_DRAW_INDEXED_INDIRECT => sum.indirect_draws += 1,
            _ => {}
        }
    }

    /// x86Sim: MTLVK_DUMP_PASSES: log a compute command's buffer bindings, bytes and dispatches, and collect its
    /// textures for the dump at C_CS_END.
    fn dump_compute_command(&self, id: u64, kind: u32, body: &[u8], dump_targets: &mut Vec<(Texture, u64)>) {
        let mut c = Rd::new(body);
        match kind {
            C_CS_DISPATCH => {
                let (k, _) = (c.u32(), c.u32());
                let g = [c.u64(), c.u64(), c.u64(), c.u64(), c.u64(), c.u64()];
                eprintln!("mtlvk: cb {id:#x} dispatch kind {k} {g:?}");
            }
            C_CS_BUFFER | C_CS_BUFFER_OFFSET => {
                let b = if kind == C_CS_BUFFER { c.u64() } else { 0 };
                let (off, index) = (c.u64(), c.u32());
                let mut head = String::new();
                if let Ok(buf) = self.buf(b) {
                    if let (Some(p), true) = (buf.contents(), off < buf.length()) {
                        let n = (buf.length() - off).min(64) as usize;
                        // SAFETY: within the buffer.
                        let bytes = unsafe { std::slice::from_raw_parts(p.as_ptr().add(off as usize), n) };
                        let words: Vec<u32> = bytes.as_chunks::<4>().0.iter().map(|w| u32::from_le_bytes(*w)).collect();
                        head = format!("len {} {words:?}", buf.length());
                    }
                }
                eprintln!("mtlvk: cb {id:#x} compute buffer [{index}] {b:#x} +{off} {head}");
            }
            C_CS_BYTES => {
                let (index, len) = (c.u32(), c.u32());
                let words: Vec<u32> = c
                    .bytes(len as usize)
                    .chunks(4)
                    .map(|w| {
                        let mut a = [0u8; 4];
                        a[..w.len()].copy_from_slice(w);
                        u32::from_le_bytes(a)
                    })
                    .collect();
                eprintln!("mtlvk: cb {id:#x} compute bytes [{index}]: {words:?}");
            }
            C_CS_TEXTURE => {
                if let Ok(t) = self.tex(c.u64()) {
                    dump_targets.push((t.clone(), 0));
                }
            }
            _ => {}
        }
    }

    /// x86Sim: MTLVK_DUMP_PASSES: copy `targets` (texture, level) into new buffers at this point of `cb`.
    #[allow(clippy::too_many_arguments)]
    fn dump_now(&self, cb: &CommandBuffer, targets: &mut Vec<(Texture, u64)>, dumps: &mut Vec<(String, Buffer)>, dir: &str, id: u64, npass: u32, tag: &str) -> Res<()> {
        let n = DUMPED.load(std::sync::atomic::Ordering::Relaxed);
        let mut be = cb.blit_command_encoder().map_err(err("blit encoder"))?;
        for (i, (t, level)) in targets.drain(..).enumerate() {
            let td = *t.descriptor();
            let bpp = match td.pixel_format.as_raw() {
                10 | 13 => 1,
                30 | 25 => 2,
                65 | 70 | 71 | 80 | 81 | 90 | 92 | 93 | 94 | 53 | 54 | 55 => 4,
                105 | 115 => 8,
                125 => 16,
                _ => 0,
            };
            if bpp == 0 || td.sample_count > 1 {
                continue;
            }
            let (w, h) = ((td.width as u64 >> level).max(1), (td.height as u64 >> level).max(1));
            let bpr = (w * bpp).div_ceil(256) * 256;
            let st = own_buffer(&self.device, bpr * h)?;
            let layout = BufferLayout { offset: 0, bytes_per_row: bpr, bytes_per_image: bpr * h };
            if let Err(e) = be.copy_from_texture_to_buffer(&t, place(0, level, [0; 3]), [w as u32, h as u32, 1], &st, layout) {
                eprintln!("mtlvk: dump copy f{} {w}x{h} level {level}: {e}", td.pixel_format.as_raw());
                continue;
            }
            dumps.push((format!("{dir}/cb{n:04}-{id:x}-{tag}{npass:02}-a{i}-l{level}-f{}-{w}x{h}-r{bpr}.raw", td.pixel_format.as_raw()), st));
        }
        be.end_encoding();
        Ok(())
    }

    fn blit_command(&self, enc: &mut BlitCommandEncoder, kind: u32, c: &mut Rd) -> Res<()> {
        match kind {
            C_COPY_BB => {
                let (s, so, d, dof, n) = (c.u64(), c.u64(), c.u64(), c.u64(), c.u64());
                self.gpu_written.borrow_mut().insert(d);
                enc.copy_from_buffer_to_buffer(self.buf(s)?, so, self.buf(d)?, dof, n).map_err(err("copy buffer"))?;
            }
            C_COPY_BT => {
                let (s, so, bpr, bpi) = (c.u64(), c.u64(), c.u64(), c.u64());
                let size = origin3(c.u64(), c.u64(), c.u64());
                let d = c.u64();
                let (slice, level) = (c.u32() as u64, c.u32() as u64);
                if KNOBS.log_passes {
                    eprintln!("mtlvk: blit buffer {s:#x} -> texture {d:#x} slice {slice} level {level}");
                }
                let origin = origin3(c.u64(), c.u64(), c.u64());
                self.mark(d);
                let layout = BufferLayout { offset: so, bytes_per_row: bpr, bytes_per_image: bpi };
                enc.copy_from_buffer(self.buf(s)?, layout, size, self.tex(d)?, place(slice, level, origin)).map_err(err("copy buffer to texture"))?;
            }
            C_COPY_TB => {
                let s = c.u64();
                let (slice, level) = (c.u32() as u64, c.u32() as u64);
                let origin = origin3(c.u64(), c.u64(), c.u64());
                let size = origin3(c.u64(), c.u64(), c.u64());
                let (d, dof, bpr, bpi) = (c.u64(), c.u64(), c.u64(), c.u64());
                self.gpu_written.borrow_mut().insert(d);
                let layout = BufferLayout { offset: dof, bytes_per_row: bpr, bytes_per_image: bpi };
                enc.copy_from_texture_to_buffer(self.tex(s)?, place(slice, level, origin), size, self.buf(d)?, layout).map_err(err("copy texture to buffer"))?;
            }
            C_COPY_TT => {
                let s = c.u64();
                let (ss, sl) = (c.u32() as u64, c.u32() as u64);
                let so = origin3(c.u64(), c.u64(), c.u64());
                let size = origin3(c.u64(), c.u64(), c.u64());
                let d = c.u64();
                if KNOBS.log_passes {
                    eprintln!("mtlvk: blit texture -> texture {d:#x}");
                }
                let (ds, dl) = (c.u32() as u64, c.u32() as u64);
                let dor = origin3(c.u64(), c.u64(), c.u64());
                self.mark(d);
                enc.copy_from_texture(self.tex(s)?, place(ss, sl, so), size, self.tex(d)?, place(ds, dl, dor)).map_err(err("copy texture"))?;
            }
            C_FILL => {
                let (b, start, len, v) = (c.u64(), c.u64(), c.u64(), c.u32());
                self.gpu_written.borrow_mut().insert(b);
                enc.fill_buffer(self.buf(b)?, start..start + len, v as u8).map_err(err("fill"))?;
            }
            _ => {
                let t = c.u64();
                if KNOBS.log_passes {
                    eprintln!("mtlvk: blit kind {kind} texture {t:#x}");
                }
                enc.generate_mipmaps(self.tex(t)?).map_err(err("mipmaps"))?;
            }
        }
        Ok(())
    }

    fn compute_command(&self, enc: &mut ComputeCommandEncoder, kind: u32, c: &mut Rd) -> Res<()> {
        let e = |e: metal2vulkan_runtime::Error| e.to_string();
        match kind {
            C_CS_PIPELINE => {
                let id = c.u64();
                let failed = matches!(self.objs.get(&id), Some(Obj::PsoFailed));
                self.skip_draws.set(failed);
                if !failed {
                    let pso = self.pso(id)?;
                    self.writable.set([0, 0, pso.buffer_masks().1]);
                    enc.set_compute_pipeline_state(pso).map_err(e)?;
                }
            }
            C_CS_BUFFER => {
                let (b, off, index) = (c.u64(), c.u64(), c.u32());
                BOUND.with(|m| m.borrow_mut().insert((2, index), (b, off)));
                let b = if b == 0 { None } else { Some(self.buf(b)?) };
                enc.set_buffer(b, off, index).map_err(e)?;
            }
            C_CS_BUFFER_OFFSET => {
                let (off, index) = (c.u64(), c.u32());
                enc.set_buffer_offset(off, index).map_err(e)?;
            }
            C_CS_STAGE_IN_REGION => {
                let v = [c.u64(), c.u64(), c.u64(), c.u64(), c.u64(), c.u64()];
                let w = |i: usize| u32::try_from(v[i]).unwrap_or(u32::MAX);
                enc.set_stage_in_region(Region { origin: [w(0), w(1), w(2)], size: [w(3), w(4), w(5)] });
            }
            C_CS_BYTES => {
                let (index, len) = (c.u32(), c.u32());
                let bytes = c.bytes(len as usize);
                self.reach_in_bytes(bytes);
                enc.set_bytes(bytes, index).map_err(e)?;
            }
            C_CS_TEXTURE => {
                let (t, index) = (c.u64(), c.u32());
                if KNOBS.log_passes {
                    eprintln!("mtlvk: compute texture {t:#x} index {index}");
                }
                // a host-written proxy has no ShaderWrite usage: a kernel only reads it, and a copy back would put
                // its last refresh over what the guest's CPU wrote to the surface since
                let root = *self.proxy_views.get(&t).unwrap_or(&t);
                if !self.proxies.get(&root).is_some_and(|p| p.host_written) {
                    self.mark(t);
                }
                let t = if t == 0 { None } else { Some(self.tex(t)?) };
                enc.set_texture(t, index).map_err(e)?;
            }
            C_CS_SAMPLER => {
                let (s, index, has_lod, lmin, lmax) = (c.u64(), c.u32(), c.u32(), c.f32(), c.f32());
                let s = if s == 0 { None } else { Some(self.sampler(s)?) };
                if has_lod != 0 {
                    enc.set_sampler_state_with_lod_clamps(s, lmin, lmax, index).map_err(e)?;
                } else {
                    enc.set_sampler_state(s, index).map_err(e)?;
                }
            }
            C_CS_TGMEM => {
                let (len, index) = (c.u32(), c.u32());
                enc.set_threadgroup_memory_length(len, index).map_err(e)?;
            }
            C_CS_DISPATCH => {
                self.note_writes();
                let (k, _) = (c.u32(), c.u32());
                let grid = origin3(c.u64(), c.u64(), c.u64());
                let group = origin3(c.u64(), c.u64(), c.u64());
                if !self.skip_draws.get() {
                    if k == 0 { enc.dispatch_threads(grid, group) } else { enc.dispatch_threadgroups(grid, group) }.map_err(e)?;
                }
            }
            C_CS_DISPATCH_INDIRECT => {
                self.note_writes();
                let (ib, off) = (c.u64(), c.u64());
                let group = origin3(c.u64(), c.u64(), c.u64());
                if !self.skip_draws.get() {
                    enc.dispatch_threadgroups_with_indirect_buffer(self.buf(ib)?, off, group).map_err(e)?;
                }
            }
            C_CS_BARRIER => {
                // the runtime's barrier covers every scope (buffers, textures, render targets)
                let _scope = c.u64();
                enc.memory_barrier();
            }
            C_CS_USE => {
                let (res, usage, is_tex) = (c.u64(), c.u32(), c.u32());
                let usage = resource_usage(usage);
                let r = if is_tex != 0 { Resource::Texture(self.tex(res)?) } else { Resource::Buffer(self.buf(res)?) };
                enc.use_resource(r, usage).map_err(e)?;
            }
            _ => return Err(format!("unknown compute command {kind}")),
        }
        Ok(())
    }

    /// x86Sim: a draw the runtime refuses (a pipeline whose shader-side stencil this device can't
    /// shadow, ...) records nothing and changes nothing (metal2vulkan-runtime render.rs), so it is
    /// skipped alone, as Metal's driver would draw what it can. Failing the command buffer instead
    /// dropped everything encoded after it: visionOS's Home View icons, rendered later in the same
    /// buffer as a stencil-export draw, went black for good. Logged the first 8 times per message.
    fn drawn(&self, r: Result<(), metal2vulkan_runtime::Error>) {
        if KNOBS.draw_stats {
            static TALLY: std::sync::Mutex<Option<(u64, std::collections::HashMap<String, u64>)>> = std::sync::Mutex::new(None);
            let mut g = TALLY.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let (n, map) = g.get_or_insert_with(Default::default);
            *map.entry(CUR_PSO.with(|c| c.borrow().clone())).or_default() += 1;
            *n += 1;
            if *n % 20000 == 0 {
                let mut v: Vec<_> = map.iter().collect();
                v.sort_by(|a, b| b.1.cmp(a.1));
                eprintln!("mtlvk draw stats after {n} draws:");
                for (k, c) in v.iter().take(30) {
                    eprintln!("  {c:7} {k}");
                }
                map.clear();
            }
        }
        if let Err(e) = r {
            static SEEN: std::sync::Mutex<Option<std::collections::HashMap<String, u32>>> = std::sync::Mutex::new(None);
            let msg = e.to_string();
            let mut g = SEEN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let n = g.get_or_insert_with(Default::default).entry(msg.clone()).or_insert(0);
            *n += 1;
            if *n <= 8 {
                eprintln!("mtlvk: draw refused, skipped ({msg}){}", if *n == 8 { "; not logged again" } else { "" });
            }
        }
    }

    fn render_command(&self, enc: &mut RenderCommandEncoder, kind: u32, c: &mut Rd) -> Res<()> {
        let e = |e: metal2vulkan_runtime::Error| e.to_string();
        match kind {
            C_RE_PIPELINE => {
                let id = c.u64();
                let failed = matches!(self.objs.get(&id), Some(Obj::RpsFailed));
                if KNOBS.log_passes {
                    eprintln!("mtlvk:   pipeline {id:#x}{}", if failed { " (failed: draws skipped)" } else { "" });
                }
                if let Some(want) = &KNOBS.dump_sampled_by {
                    let m = PIPE_NAMES.with(|p| p.borrow().get(&id).is_some_and(|n| n == want));
                    SAMPLED_MATCH.with(|c| c.set(m));
                }
                let skip_named =
                    SKIP_PASS_RESOLVES.with(|c| c.get()) && KNOBS.skip_frag.as_ref().is_some_and(|l| PIPE_NAMES.with(|p| p.borrow().get(&id).is_some_and(|n| l.split(',').any(|x| x == n))));
                // x86Sim perf: MTLVK_SKIP_PSO=a,b skips the draws of pipelines whose name ("vertex/fragment")
                // holds any of them (what a pipeline costs the GPU, by leaving it out); MTLVK_DRAW_STATS=1
                // counts draws by pipeline name
                let name = self.pso_names.get(&id).map(String::as_str).unwrap_or("?");
                let skip_pso = KNOBS.skip_pso.as_ref().is_some_and(|l| l.split(',').any(|x| !x.is_empty() && name.contains(x)));
                if KNOBS.draw_stats {
                    CUR_PSO.with(|c| *c.borrow_mut() = name.to_string());
                }
                self.skip_draws.set(failed || SKIP_PASS.with(|c| c.get()) || skip_named || skip_pso);
                if !failed {
                    let rps = self.rps(id)?;
                    let (vertex, fragment) = rps.writable_buffer_masks();
                    self.writable.set([vertex, fragment, 0]);
                    enc.set_render_pipeline_state(rps).map_err(e)?;
                }
            }
            C_RE_BUFFER => {
                let (b, off, stage, index) = (c.u64(), c.u64(), c.u32(), c.u32());
                BOUND.with(|m| {
                    m.borrow_mut().insert((stage, index), (b, off));
                });
                if KNOBS.log_passes {
                    eprintln!("mtlvk:   buffer {b:#x} +{off} stage {stage} index {index}");
                }
                let b = if b == 0 { None } else { Some(self.buf(b)?) };
                if SAMPLED_MATCH.with(|c| c.get()) {
                    if let Some(Some(p)) = b.map(|b| b.contents()) {
                        let n = 64.min(b.map(|b| b.length()).unwrap_or(0).saturating_sub(off)) as usize;
                        let bytes = unsafe { std::slice::from_raw_parts(p.as_ptr().add(off as usize) as *const u8, n) };
                        eprintln!("mtlvk:   stage {stage} buffer {index} +{off}: {:02x?}", bytes);
                    } else {
                        eprintln!("mtlvk:   stage {stage} buffer {index} +{off}: not host-visible");
                    }
                }
                if stage == 0 { enc.set_vertex_buffer(b, off, index) } else { enc.set_fragment_buffer(b, off, index) }.map_err(e)?;
            }
            C_RE_BUFFER_OFFSET => {
                let (off, stage, index) = (c.u64(), c.u32(), c.u32());
                BOUND.with(|m| {
                    if let Some(e) = m.borrow_mut().get_mut(&(stage, index)) {
                        e.1 = off;
                    }
                });
                if KNOBS.log_passes {
                    eprintln!("mtlvk:   buffer offset +{off} stage {stage} index {index}");
                }
                if stage == 0 { enc.set_vertex_buffer_offset(off, index) } else { enc.set_fragment_buffer_offset(off, index) }.map_err(e)?;
            }
            C_RE_BYTES => {
                let (stage, index, len, _) = (c.u32(), c.u32(), c.u32(), c.u32());
                let bytes = c.bytes(len as usize);
                self.reach_in_bytes(bytes);
                if SAMPLED_MATCH.with(|c| c.get()) {
                    eprintln!("mtlvk:   stage {stage} bytes {index}: {:02x?}", &bytes[..bytes.len().min(64)]);
                }
                if stage == 0 { enc.set_vertex_bytes(bytes, index) } else { enc.set_fragment_bytes(bytes, index) }.map_err(e)?;
            }
            C_RE_TEXTURE => {
                let (t, stage, index) = (c.u64(), c.u32(), c.u32());
                if KNOBS.log_passes {
                    let dims = if t == 0 {
                        String::new()
                    } else {
                        self.tex(t).map(|x| format!(" {}x{} f{}", x.descriptor().width, x.descriptor().height, x.descriptor().pixel_format.as_raw())).unwrap_or_default()
                    };
                    eprintln!("mtlvk:   texture {t:#x} stage {stage} index {index}{dims}");
                }
                let t = if t == 0 { None } else { Some(self.tex(t)?) };
                if let Some(t) = t {
                    if SAMPLED_MATCH.with(|c| c.get()) {
                        SAMPLED.with(|v| v.borrow_mut().push((t.clone(), 0)));
                    }
                }
                if stage == 0 { enc.set_vertex_texture(t, index) } else { enc.set_fragment_texture(t, index) }.map_err(e)?;
            }
            C_RE_SAMPLER => {
                let (s, stage, index, has_lod, lmin, lmax) = (c.u64(), c.u32(), c.u32(), c.u32(), c.f32(), c.f32());
                let s = if s == 0 { None } else { Some(self.sampler(s)?) };
                if has_lod != 0 {
                    if stage == 0 { enc.set_vertex_sampler_state_with_lod_clamps(s, lmin, lmax, index) } else { enc.set_fragment_sampler_state_with_lod_clamps(s, lmin, lmax, index) }.map_err(e)?;
                } else if stage == 0 {
                    enc.set_vertex_sampler_state(s, index).map_err(e)?;
                } else {
                    enc.set_fragment_sampler_state(s, index).map_err(e)?;
                }
            }
            C_RE_VIEWPORT => {
                let v = viewport(c);
                enc.set_viewport(v).map_err(|x| format!("{x} ({v:?})"))?;
            }
            C_RE_SCISSOR => {
                let s = ScissorRect { x: c.u64(), y: c.u64(), width: c.u64(), height: c.u64() };
                enc.set_scissor_rect(s);
            }
            C_RE_VIEWPORTS => {
                let n = c.u32() as usize;
                c.u32();
                let vs: Vec<Viewport> = (0..n.min(16)).map(|_| viewport(c)).collect();
                enc.set_viewports(&vs).map_err(e)?;
            }
            C_RE_SCISSORS => {
                let n = c.u32() as usize;
                c.u32();
                let rs: Vec<ScissorRect> = (0..n.min(16)).map(|_| ScissorRect { x: c.u64(), y: c.u64(), width: c.u64(), height: c.u64() }).collect();
                enc.set_scissor_rects(&rs).map_err(e)?;
            }
            C_RE_CULL => enc.set_cull_mode(CullMode::try_from(c.u32()).map_err(err("cull mode"))?),
            C_RE_WINDING => enc.set_front_facing_winding(Winding::try_from(c.u32()).map_err(err("winding"))?),
            C_RE_FILL => enc.set_triangle_fill_mode(TriangleFillMode::try_from(c.u32()).map_err(err("fill mode"))?).map_err(e)?,
            C_RE_DEPTH_CLIP => enc.set_depth_clip_mode(DepthClipMode::try_from(c.u32()).map_err(err("clip mode"))?).map_err(e)?,
            C_RE_DEPTH_BIAS => {
                let (b, s, cl) = (c.f32(), c.f32(), c.f32());
                enc.set_depth_bias(b, s, cl);
            }
            C_RE_STENCIL_REF => {
                let (f, b) = (c.u32(), c.u32());
                enc.set_stencil_front_back_reference_value(f, b);
            }
            C_RE_BLEND_COLOR => {
                let (r, g, b, a) = (c.f32(), c.f32(), c.f32(), c.f32());
                enc.set_blend_color(r, g, b, a);
            }
            C_RE_DSS => {
                let id = c.u64();
                let s = if id == 0 { None } else { Some(self.dss(id)?) };
                enc.set_depth_stencil_state(s).map_err(e)?;
            }
            C_RE_DRAW => {
                self.note_writes();
                let (p, start, count, inst, base) = (c.u32(), c.u32(), c.u32(), c.u32(), c.u32());
                if KNOBS.log_passes {
                    eprintln!("mtlvk:   draw {count} vertices x{inst}{}", if self.skip_draws.get() { " skipped" } else { "" });
                }
                if SAMPLED_MATCH.with(|c| c.get()) {
                    let bound: Vec<((u32, u32), (u64, u64))> = BOUND.with(|m| m.borrow().iter().map(|(k, v)| (*k, *v)).collect());
                    for ((stage, index), (b, off)) in bound {
                        if let Ok(b) = self.buf(b) {
                            if let Some(p) = b.contents() {
                                let n = 48.min(b.length().saturating_sub(off)) as usize;
                                let bytes = unsafe { std::slice::from_raw_parts(p.as_ptr().add(off as usize) as *const u8, n) };
                                eprintln!("mtlvk:     at draw: stage {stage} buffer {index} +{off}: {:02x?}", bytes);
                            }
                        }
                    }
                }
                let p = PrimitiveType::try_from(p).map_err(err("primitive"))?;
                if !self.skip_draws.get() {
                    self.drawn(enc.draw_primitives(p, start, count, inst, base));
                }
            }
            C_RE_DRAW_INDEXED => {
                self.note_writes();
                let (p, count, it, inst) = (c.u32(), c.u32(), c.u32(), c.u32());
                if KNOBS.log_passes {
                    eprintln!("mtlvk:   draw indexed {count} x{inst}{}", if self.skip_draws.get() { " skipped" } else { "" });
                }
                let (ib, off, base_vertex, base_inst) = (c.u64(), c.u64(), c.i32(), c.u32());
                let p = PrimitiveType::try_from(p).map_err(err("primitive"))?;
                let it = IndexType::try_from(it).map_err(err("index type"))?;
                if !self.skip_draws.get() {
                    let indices = IndexBuffer { buffer: self.buf(ib)?, offset: off, index_type: it };
                    self.drawn(enc.draw_indexed_primitives(p, count, indices, inst, base_vertex, base_inst));
                }
            }
            C_RE_DRAW_INDIRECT => {
                self.note_writes();
                let (p, _pad, ib, off) = (c.u32(), c.u32(), c.u64(), c.u64());
                let p = PrimitiveType::try_from(p).map_err(err("primitive"))?;
                if !self.skip_draws.get() {
                    self.drawn(enc.draw_primitives_indirect(p, self.buf(ib)?, off));
                }
            }
            C_RE_DRAW_INDEXED_INDIRECT => {
                self.note_writes();
                let (p, it, xb, xoff, ib, off) = (c.u32(), c.u32(), c.u64(), c.u64(), c.u64(), c.u64());
                let p = PrimitiveType::try_from(p).map_err(err("primitive"))?;
                let it = IndexType::try_from(it).map_err(err("index type"))?;
                if !self.skip_draws.get() {
                    let indices = IndexBuffer { buffer: self.buf(xb)?, offset: xoff, index_type: it };
                    self.drawn(enc.draw_indexed_primitives_indirect(p, indices, self.buf(ib)?, off));
                }
            }
            C_RE_USE => {
                let (res, usage, is_tex) = (c.u64(), c.u32(), c.u32());
                let usage = resource_usage(usage);
                let r = if is_tex != 0 { Resource::Texture(self.tex(res)?) } else { Resource::Buffer(self.buf(res)?) };
                enc.use_resource(r, usage).map_err(e)?;
            }
            _ => return Err(format!("unknown render command {kind}")),
        }
        Ok(())
    }

    /// Notes the buffers the draw or dispatch about to be encoded may write (`gpu_written`).
    fn note_writes(&self) {
        let writable = self.writable.get();
        if writable.contains(&u32::MAX) {
            self.gpu_writes_anywhere.set(true);
        }
        if writable != [0; 3] {
            let slots = |(stage, index): (u32, u32)| writable.get(stage as usize).and_then(|w| w.checked_shr(index)).is_some_and(|w| w & 1 != 0);
            BOUND.with(|m| self.gpu_written.borrow_mut().extend(m.borrow().iter().filter(|(k, _)| slots(**k)).map(|(_, b)| b.0)));
        }
    }

    /// `len` bytes from byte `at` of what is bound as `b`, as they are at the commit; `None` where the GPU may change
    /// them before the draw.
    fn bound_bytes<'a>(&'a self, b: Bound<'a>, at: u64, len: u64) -> Option<&'a [u8]> {
        let (id, offset) = match b {
            Bound::Bytes(b) => return b.get(usize::try_from(at).ok()?..),
            Bound::Buffer(id, offset) => (id, offset),
        };
        if self.gpu_writes_anywhere.get() || self.gpu_written.borrow().contains(&id) {
            return None;
        }
        let (start, whole) = match (self.mirrors.get(&id), self.objs.get(&id)) {
            (Some(m), _) => (m.ptr as *const u8, m.len as u64),
            (None, Some(Obj::Buf(b))) => (b.contents()?.as_ptr().cast_const().cast(), b.length()),
            _ => return None,
        };
        let at = offset.checked_add(at).filter(|&at| at < whole)?;
        // SAFETY: inside the live mapping; Metal leaves a buffer a committed command buffer reads alone, and one the guest
        // writes all the same gives other numbers, which `hidden` checks as any.
        Some(unsafe { std::slice::from_raw_parts(start.add(at as usize), len.min(whole - at) as usize) })
    }

    /// Which of the draws of the pass `body` opens nobody will see (`crate::hidden`), from the commands `r` goes on
    /// with; none where the pass has more than one plain colour attachment, or a function of it writes memory.
    fn hidden_draws(&self, body: &[u8], mut r: Rd) -> Vec<bool> {
        let mut c = Rd::new(body);
        let mut attachments = (0..MAX_COLOR + 2).map(|_| {
            let (t, level) = (c.u64(), c.u32());
            c.bytes(5 * 4 + 4 * 8);
            let resolve = c.u64();
            c.bytes(2 * 4);
            (t, level, resolve)
        });
        let (target, level, resolve) = attachments.next().unwrap_or_default();
        let others = attachments.any(|(t, ..)| t != 0);
        let [width, height, layers, samples] = [c.u64(), c.u64(), c.u64(), c.u64()];
        let Some(Obj::Tex(t)) = self.objs.get(&target) else { return Vec::new() };
        let d = *t.descriptor();
        let size = [d.width, d.height].map(|v| (v >> level).max(1));
        let whole = [width, height].iter().zip(size).all(|(&v, s)| v == 0 || v == u64::from(s));
        if others || resolve != 0 || !whole || layers > 1 || samples > 1 || d.sample_count > 1 {
            return Vec::new();
        }
        let root = |t: u64| *self.proxy_views.get(&t).unwrap_or(&t);
        // a texture that may show the target: itself, a view of it, or another of its size over the same memory
        let shows = |t: u64| {
            let same = |x: &Texture| (x.descriptor().width, x.descriptor().height) == (d.width, d.height);
            root(t) == root(target) || matches!(self.objs.get(&t), Some(Obj::Tex(x)) if same(x))
        };
        let (mut shape, mut window, mut plain) = (None, Some(Window::whole(size)), [true; 2]);
        let mut buffers: HashMap<u32, Bound> = HashMap::new();
        let mut reads: std::collections::HashSet<(u32, u32)> = Default::default();
        let mut paints = Vec::new();
        loop {
            let (kind, size) = (r.u32(), r.u32());
            let mut c = Rd::new(r.bytes(size as usize));
            match kind {
                _ if r.short => return Vec::new(),
                C_RE_END => break,
                C_RE_PIPELINE => {
                    let id = c.u64();
                    if self.rps(id).is_ok_and(|p| p.writes_memory()) {
                        return Vec::new();
                    }
                    shape = self.shapes.get(&id);
                }
                C_RE_BUFFER => {
                    let (b, offset, stage, index) = (c.u64(), c.u64(), c.u32(), c.u32());
                    if stage == 0 {
                        buffers.insert(index, Bound::Buffer(b, offset));
                    }
                }
                C_RE_BUFFER_OFFSET => {
                    let (offset, stage, index) = (c.u64(), c.u32(), c.u32());
                    if let (0, Some(Bound::Buffer(_, o))) = (stage, buffers.get_mut(&index)) {
                        *o = offset;
                    }
                }
                C_RE_BYTES => {
                    let (stage, index, len, _) = (c.u32(), c.u32(), c.u32(), c.u32());
                    if stage == 0 {
                        buffers.insert(index, Bound::Bytes(c.bytes(len as usize)));
                    }
                }
                C_RE_TEXTURE => {
                    let (t, stage, index) = (c.u64(), c.u32(), c.u32());
                    if shows(t) {
                        reads.insert((stage, index));
                    } else {
                        reads.remove(&(stage, index));
                    }
                }
                C_RE_USE => {
                    let (id, _, texture) = (c.u64(), c.u32(), c.u32());
                    if texture != 0 && shows(id) {
                        return Vec::new();
                    }
                }
                C_RE_VIEWPORT => {
                    let v = viewport(&mut c);
                    window = window.map(|w| Window { viewport: [v.origin_x, v.origin_y, v.width, v.height], ..w });
                }
                C_RE_SCISSOR => {
                    let scissor = [c.u64(), c.u64(), c.u64(), c.u64()];
                    window = window.map(|w| Window { scissor, ..w });
                }
                C_RE_VIEWPORTS | C_RE_SCISSORS => window = None,
                C_RE_CULL => plain[0] = c.u32() == CullMode::None as u32,
                C_RE_FILL => plain[1] = c.u32() == TriangleFillMode::Fill as u32,
                C_RE_DRAW => paints.push(Paint::unknown(!reads.is_empty())),
                C_RE_DRAW_INDEXED => {
                    let (p, count, it, instances) = (c.u32(), c.u32(), c.u32(), c.u32());
                    let (ib, offset, base) = (c.u64(), c.u64(), c.i32());
                    let quad = (p, count, instances, base, plain) == (PrimitiveType::Triangle as u32, 6, 1, 0, [true; 2]);
                    let paint = shape.zip(window).filter(|_| quad).and_then(|(s, w): (&OpaqueShape, Window)| {
                        let wide = it == IndexType::UInt32 as u32;
                        let indices = self.bound_bytes(Bound::Buffer(ib, offset), 0, if wide { 24 } else { 12 })?;
                        let mut triangles = [0; 6];
                        for (i, b) in triangles.iter_mut().zip(indices.chunks_exact(if wide { 4 } else { 2 })) {
                            *i = b.iter().rev().fold(0, |v, &b| v << 8 | u32::from(b));
                        }
                        let last = u64::from(*triangles.iter().max()?);
                        let vertices = self.bound_bytes(*buffers.get(&s.vertices)?, 0, last * u64::from(s.stride) + u64::from(s.offset) + 16)?;
                        let matrix = self.bound_bytes(*buffers.get(&s.matrix)?, 0, s.matrix_offset.checked_add(64)?)?;
                        crate::hidden::rectangle(s, matrix, vertices, triangles, &w)
                    });
                    paints.push(paint.unwrap_or(Paint::unknown(!reads.is_empty())));
                }
                C_RE_DRAW_INDIRECT | C_RE_DRAW_INDEXED_INDIRECT => paints.push(Paint::unknown(!reads.is_empty())),
                C_RE_SAMPLER | C_RE_WINDING | C_RE_DEPTH_BIAS | C_RE_STENCIL_REF | C_RE_BLEND_COLOR | C_RE_DSS | C_RE_DEPTH_CLIP => {}
                _ => return Vec::new(),
            }
        }
        crate::hidden::hidden(&paints, size[1])
    }

    fn pass(&self, c: &mut Rd) -> Res<RenderPassDescriptor> {
        LAST_PASS_IDS.with(|v| v.borrow_mut().clear());
        let mut pass = RenderPassDescriptor::default();
        let att = |c: &mut Rd| -> Res<Att> {
            let t = c.u64();
            let (level, slice, plane, load, store, _pad) = (c.u32(), c.u32(), c.u32(), c.u32(), c.u32(), c.u32());
            let clear = [c.f64(), c.f64(), c.f64(), c.f64()];
            let (rt, rl, rs) = (c.u64(), c.u32(), c.u32());
            if t != 0 {
                LAST_PASS_IDS.with(|v| v.borrow_mut().push(t));
            }
            if t != 0 && KNOBS.log_passes {
                eprintln!("mtlvk: pass attachment {t:#x} level {level} slice {slice} load {load} store {store} clear {clear:?} resolve {rt:#x}");
            }
            self.mark(t);
            self.mark(rt);
            let tex = if t == 0 { None } else { Some(self.tex(t)?.clone()) };
            let resolve = (if rt == 0 { None } else { Some(self.tex(rt)?.clone()) }, rl, rs);
            Ok(Att { tex, level, slice, plane, load, store, clear, resolve })
        };
        let colors = (0..MAX_COLOR).map(|_| att(c)).collect::<Res<Vec<_>>>()?;
        let (depth, stencil) = (att(c)?, att(c)?);
        for (i, at) in colors.into_iter().enumerate() {
            if at.tex.is_none() || i >= pass.color_attachments.len() {
                continue;
            }
            let a = &mut pass.color_attachments[i];
            a.texture = at.tex;
            a.level = at.level;
            a.slice = at.slice;
            // a 3D texture's depth plane, rendered through a 2D view of that plane (read of no other type)
            a.depth_plane = at.plane;
            a.load_action = load_action(at.load)?;
            a.store_action = store_action(at.store)?;
            a.clear_color = ClearColor::new(at.clear[0], at.clear[1], at.clear[2], at.clear[3]);
            (a.resolve_texture, a.resolve_level, a.resolve_slice) = at.resolve;
        }
        if depth.tex.is_some() {
            let a = &mut pass.depth_attachment;
            a.texture = depth.tex;
            a.level = depth.level;
            a.slice = depth.slice;
            a.load_action = load_action(depth.load)?;
            a.store_action = store_action(depth.store)?;
            a.clear_depth = depth.clear[0];
            (a.resolve_texture, a.resolve_level, a.resolve_slice) = depth.resolve;
        }
        if stencil.tex.is_some() {
            let a = &mut pass.stencil_attachment;
            a.texture = stencil.tex;
            a.level = stencil.level;
            a.slice = stencil.slice;
            a.load_action = load_action(stencil.load)?;
            a.store_action = store_action(stencil.store)?;
            a.clear_stencil = stencil.clear[1] as u32;
            (a.resolve_texture, a.resolve_level, a.resolve_slice) = stencil.resolve;
        }
        let (w, h, layers, samples) = (c.u64(), c.u64(), c.u64(), c.u64());
        pass.render_target_width = w as u32;
        pass.render_target_height = h as u32;
        pass.render_target_array_length = layers as u32;
        pass.default_raster_sample_count = samples as u32;
        Ok(pass)
    }
}

/// What a pass has bound at a buffer index of its vertex stage.
#[derive(Clone, Copy)]
enum Bound<'a> {
    /// a buffer, from an offset
    Buffer(u64, u64),
    Bytes(&'a [u8]),
}

/// One attachment record of C_RENDER_PASS, its actions still raw (only an attachment with a texture reads them).
struct Att {
    tex: Option<Texture>,
    level: u32,
    slice: u32,
    plane: u32,
    load: u32,
    store: u32,
    clear: [f64; 4],
    resolve: (Option<Texture>, u32, u32),
}

/// Reads one message header, picking up SCM_RIGHTS fds that came with it.
fn recv_header(fd: RawFd) -> std::io::Result<([u8; 16], Option<RawFd>)> {
    let mut hdr = [0u8; 16];
    let mut got = 0usize;
    let mut passed = None;
    while got < 16 {
        let mut iov = libc::iovec { iov_base: hdr[got..].as_mut_ptr().cast(), iov_len: 16 - got };
        let mut cbuf = [0u64; 8];
        // SAFETY: zeroed msghdr filled with valid buffers.
        let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = cbuf.as_mut_ptr().cast();
        msg.msg_controllen = std::mem::size_of_val(&cbuf);
        // SAFETY: as above.
        let n = unsafe { libc::recvmsg(fd, &mut msg, libc::MSG_CMSG_CLOEXEC) };
        if n < 0 {
            let e = std::io::Error::last_os_error();
            if e.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(e);
        }
        if n == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        // SAFETY: walking the control messages recvmsg wrote.
        unsafe {
            let mut cm = libc::CMSG_FIRSTHDR(&msg);
            while !cm.is_null() {
                if (*cm).cmsg_level == libc::SOL_SOCKET && (*cm).cmsg_type == libc::SCM_RIGHTS {
                    let fds = ((*cm).cmsg_len as usize - libc::CMSG_LEN(0) as usize) / 4;
                    let data = libc::CMSG_DATA(cm) as *const RawFd;
                    for i in 0..fds {
                        let f = *data.add(i);
                        if passed.is_none() {
                            passed = Some(f);
                        } else {
                            libc::close(f);
                        }
                    }
                }
                cm = libc::CMSG_NXTHDR(&msg, cm);
            }
        }
        got += n as usize;
    }
    Ok((hdr, passed))
}

/// The client of a connection: its host pid and program (SO_PEERCRED), "?" where unknown
/// x86Sim (issue #295): what goes to one connection's client, in the order sent, without ever blocking the sender.
/// The runtime runs every command buffer's completed handler on one thread (m2v-complete) for every connection, and
/// the handler sends EV_CB_DONE: a blocking write to a client that stopped reading its socket (a phone wedged while it
/// dies) held that thread, and with it every other phone's completions, until the dying phone's processes were gone.
/// A message goes straight to the socket where nothing is queued ahead of it and the socket takes it whole at once;
/// otherwise it is queued for the connection's writer thread. A client that leaves more than OUTBOX_MAX queued
/// unread is cut off (its socket shut down), as it would be by a dead peer.
struct Outbox {
    fd: RawFd,
    q: Mutex<OutboxQ>,
    more: std::sync::Condvar,
}

#[derive(Default)]
struct OutboxQ {
    queued: VecDeque<Vec<u8>>,
    bytes: usize,
    /// the writer thread is writing what it took from `queued`
    busy: bool,
    /// the connection ended or the socket failed: nothing more is sent
    closed: bool,
}

const OUTBOX_MAX: usize = 256 << 20;

impl Outbox {
    /// One message; the caller's thread never waits on the client.
    fn send(&self, conn: usize, m: Vec<u8>) {
        let mut q = self.q.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if q.closed {
            return;
        }
        let mut at = 0;
        if !q.busy && q.queued.is_empty() {
            while at < m.len() {
                // SAFETY: the connection's socket, open while the outbox lives; m[at..] is valid.
                let n = unsafe { libc::send(self.fd, m[at..].as_ptr().cast(), m.len() - at, libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL) };
                if n > 0 {
                    at += n as usize;
                    continue;
                }
                let e = std::io::Error::last_os_error();
                match e.kind() {
                    std::io::ErrorKind::Interrupted => continue,
                    std::io::ErrorKind::WouldBlock => break,
                    _ => {
                        q.closed = true;
                        return;
                    }
                }
            }
            if at == m.len() {
                return;
            }
        }
        let rest = if at == 0 { m } else { m[at..].to_vec() };
        q.bytes += rest.len();
        q.queued.push_back(rest);
        if q.bytes > OUTBOX_MAX {
            eprintln!("{} mtlvk: conn{conn}: client read nothing of {} MB sent: cut off", log_time(), q.bytes >> 20);
            q.closed = true;
            q.queued.clear();
            // SAFETY: the connection's socket; its reader sees the end and the connection closes.
            unsafe { libc::shutdown(self.fd, libc::SHUT_RDWR) };
        }
        self.more.notify_one();
    }

    /// The connection ended: nothing more is sent, and a writer blocked on a client that reads nothing is let go.
    fn close(&self) {
        let mut q = self.q.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        q.closed = true;
        q.queued.clear();
        // SAFETY: the connection's socket, still open (serve's stream outlives the outbox's close).
        unsafe { libc::shutdown(self.fd, libc::SHUT_RDWR) };
        self.more.notify_one();
    }

    /// The writer thread: writes what `send` queued, blocking, until the connection ends.
    fn write_queued(&self, mut stream: UnixStream, conn: usize) {
        let mut q = self.q.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        loop {
            while q.queued.is_empty() && !q.closed {
                q = self.more.wait(q).unwrap_or_else(std::sync::PoisonError::into_inner);
            }
            if q.closed {
                return;
            }
            let took: Vec<Vec<u8>> = q.queued.drain(..).collect();
            q.bytes = 0;
            q.busy = true;
            drop(q);
            let t0 = std::time::Instant::now();
            let ok = took.iter().all(|m| stream.write_all(m).is_ok());
            let waited = t0.elapsed();
            if waited.as_secs_f64() >= 1.0 {
                eprintln!("{} mtlvk: conn{conn}: client took {:.1} s to read its replies ({})", log_time(), waited.as_secs_f64(), if ok { "read" } else { "gone" });
            }
            q = self.q.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            q.busy = false;
            if !ok {
                q.closed = true;
                q.queued.clear();
            }
        }
    }
}

/// x86Sim (issue #295): wall-clock local time for mtlvk.log's connect, close and hang lines ("2026-12-11
/// 00:26:34.950"), to line them up with the journal and the phones' logs.
pub fn log_time() -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    let t = now.as_secs() as libc::time_t;
    // SAFETY: zeroed tm filled by localtime_r from a valid time_t.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&t, &mut tm) };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec,
        now.subsec_millis()
    )
}

/// x86Sim (issue #295): the phone a client process belongs to: its systemd scope (a boot's "x86sim-<pid>.scope", the
/// unit the journal names at the phone's end), where it runs in one.
fn scope_of(pid: i32) -> Option<String> {
    let cg = std::fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()?;
    let unit = cg.lines().find_map(|l| l.strip_prefix("0::"))?.rsplit('/').find(|c| c.ends_with(".scope") || c.ends_with(".service"))?;
    Some(unit.to_string())
}

fn peer_of(fd: std::os::fd::RawFd) -> String {
    let mut cred = libc::ucred { pid: 0, uid: 0, gid: 0 };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: fd is the connection's socket; cred and len are valid for the call
    let r = unsafe { libc::getsockopt(fd, libc::SOL_SOCKET, libc::SO_PEERCRED, &mut cred as *mut _ as *mut libc::c_void, &mut len) };
    if r != 0 || cred.pid <= 0 {
        return "?".into();
    }
    let prog = std::fs::read(format!("/proc/{}/cmdline", cred.pid))
        .ok()
        .and_then(|c| c.split(|b| *b == 0).next().map(|a| String::from_utf8_lossy(a).rsplit('/').next().unwrap_or("").to_string()))
        .unwrap_or_default();
    match scope_of(cred.pid) {
        Some(scope) => format!("pid {} {prog}, {scope}", cred.pid),
        None => format!("pid {} {prog}", cred.pid),
    }
}

pub fn serve(n: usize, device: Device, stream: UnixStream) {
    let fd = stream.as_raw_fd();
    let peer = peer_of(fd);
    let outbox = Arc::new(Outbox { fd, q: Mutex::new(OutboxQ::default()), more: std::sync::Condvar::new() });
    let writer = stream.try_clone().expect("clone stream");
    let ob = outbox.clone();
    if let Err(e) = std::thread::Builder::new().name(format!("conn{n}-out")).spawn(move || ob.write_queued(writer, n)) {
        eprintln!("{} mtlvk: conn{n} ({peer}): no writer thread: {e}", log_time());
        return;
    }
    let ob = outbox.clone();
    let out: Sink = Arc::new(move |op, seq, payload: Vec<u8>| {
        let mut m = Vec::with_capacity(16 + payload.len());
        m.extend_from_slice(&op.to_le_bytes());
        m.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        m.extend_from_slice(&seq.to_le_bytes());
        m.extend_from_slice(&payload);
        ob.send(n, m);
    });
    // the writer thread ends with the connection, whichever way serve returns
    struct CloseOutbox(Arc<Outbox>);
    impl Drop for CloseOutbox {
        fn drop(&mut self) {
            self.0.close();
        }
    }
    let _close = CloseOutbox(outbox);
    let mut state = match State::new(device, out.clone()) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{} mtlvk: conn{n} ({peer}): {e}", log_time());
            return;
        }
    };
    state.conn = n;
    state.peer = peer.clone();
    crate::hang::connected(n, &peer);
    crate::bufstate::indices(true);
    let mut reader = &stream;
    eprintln!("{} mtlvk: conn{n}: connected ({peer}); {}", log_time(), index_use());
    let closed = |why: String, state: State| {
        let in_flight = crate::hang::in_flight(n);
        drop(state);
        crate::hang::closed(n);
        crate::bufstate::indices(true);
        eprintln!("{} mtlvk: conn{n}: closed ({why}; {peer}; {in_flight} command buffer(s) in flight); {}", log_time(), index_use());
    };
    loop {
        let (hdr, passed) = match recv_header(fd) {
            Ok(h) => h,
            Err(e) => {
                closed(e.to_string(), state);
                return;
            }
        };
        let op = u32::from_le_bytes(hdr[0..4].try_into().unwrap());
        let size = u32::from_le_bytes(hdr[4..8].try_into().unwrap()) as usize;
        let seq = u64::from_le_bytes(hdr[8..16].try_into().unwrap());
        let mut payload = vec![0u8; size];
        if reader.read_exact(&mut payload).is_err() {
            closed("truncated message".into(), state);
            return;
        }
        if state.log {
            eprintln!("mtlvk: conn{n}: op {op} size {size} seq {seq}{}", if passed.is_some() { " +fd" } else { "" });
        }
        // SAFETY: recvmsg gave us this fd; nothing else owns it.
        let reply = state.handle(op, &payload, passed.map(|f| unsafe { OwnedFd::from_raw_fd(f) }));
        if let Some(reply) = reply {
            if seq != 0 {
                out(op | REPLY, seq, reply);
            }
        }
    }
}

/// Exercises the handlers on this GPU the way metalhostd drives them, with a memfd as the app's memory.
pub fn selftest(device: &Device) -> Res<()> {
    let (tx, rx) = std::sync::mpsc::channel::<(u32, Vec<u8>)>();
    let tx = Mutex::new(tx);
    let mut s = State::new(
        device.clone(),
        Arc::new(move |op, _, p| {
            let _ = tx.lock().unwrap().send((op, p));
        }),
    )?;
    s.log = true;
    let h = s.handle(HELLO, &[], None).unwrap();
    let mut r = Rd::new(&h);
    let (reg, _, _, _, nl) = (r.u64(), r.u64(), r.u64(), r.u32(), r.u32());
    println!("hello: registryID {reg:#x} name {}", String::from_utf8_lossy(r.bytes(nl as usize)));

    // the app's buffer: a memfd mapped here (as metalhostd maps it), handed over by fd
    const LEN: usize = 64 * 64 * 4;
    // SAFETY: plain syscalls.
    let memfd = unsafe { libc::memfd_create(c"selftest".as_ptr(), 0) };
    unsafe { libc::ftruncate(memfd, (2 * LEN) as i64) };
    let app = unsafe { libc::mmap(std::ptr::null_mut(), 2 * LEN, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, memfd, 0) } as *mut u8;
    let app = unsafe { std::slice::from_raw_parts_mut(app, 2 * LEN) };
    for (i, b) in app[..LEN].iter_mut().enumerate() {
        *b = (i % 251) as u8;
    }
    let mut w = Wr::default();
    w.u64(1).u64((2 * LEN) as u64).u64(0).u64(0).u32(1).u32(1);
    let rep = s.handle(BUF_NEW, &w.0, Some(unsafe { OwnedFd::from_raw_fd(libc::dup(memfd)) })).unwrap();
    let mut r = Rd::new(&rep);
    let (st, copied) = (r.u32() as i32, r.u32());
    println!("buffer: status {st} copied {copied} mirrored {}", s.mirrors.contains_key(&1));
    if st != 0 {
        return Err("BUF_NEW failed".into());
    }
    // texture 64x64 RGBA8, private, render target
    let mut w = Wr::default();
    w.u64(2).u32(2).u32(70).u64(64).u64(64).u64(1).u32(1).u32(1).u64(1).u64(0x20).u64(0x4 | 0x1).u32(0x05040302).u32(1);
    let rep = s.handle(TEX_NEW, &w.0, None).unwrap();
    if rep[0] != 0 {
        return Err("TEX_NEW failed".into());
    }
    let mut w = Wr::default();
    w.u64(3);
    s.handle(QUEUE_NEW, &w.0, None);
    let mut w = Wr::default();
    w.u64(4).u32(1).u32(0);
    s.handle(EVENT_NEW, &w.0, None);

    // cb: clear texture to (0.25, 0.5, 0.75, 1), copy it into the second half of the buffer, copy the first
    // half's first 16 bytes over its last 16 bytes, signal event 4 = 7
    let mut pass = Wr::default();
    for i in 0..MAX_COLOR {
        pass.u64(if i == 0 { 2 } else { 0 }).u32(0).u32(0).u32(0).u32(2).u32(1).u32(0);
        pass.f64(0.25).f64(0.5).f64(0.75).f64(1.0).u64(0).u32(0).u32(0);
    }
    for _ in 0..2 {
        pass.u64(0).u32(0).u32(0).u32(0).u32(0).u32(0).u32(0).f64(0.0).f64(0.0).f64(0.0).f64(0.0).u64(0).u32(0).u32(0);
    }
    pass.u64(64).u64(64).u64(0).u64(1);
    let mut cmds = Wr::default();
    cmds.u32(C_RENDER_PASS).u32(pass.0.len() as u32).bytes(&pass.0);
    let mut tb = Wr::default();
    tb.u64(2).u32(0).u32(0).u64(0).u64(0).u64(0).u64(64).u64(64).u64(1).u64(1).u64(LEN as u64).u64(256).u64(LEN as u64).u64(0);
    cmds.u32(C_COPY_TB).u32(tb.0.len() as u32).bytes(&tb.0);
    let mut bb = Wr::default();
    bb.u64(1).u64(0).u64(1).u64((LEN - 16) as u64).u64(16);
    cmds.u32(C_COPY_BB).u32(bb.0.len() as u32).bytes(&bb.0);
    let mut sg = Wr::default();
    sg.u64(4).u64(7);
    cmds.u32(C_SIGNAL).u32(sg.0.len() as u32).bytes(&sg.0);
    let mut w = Wr::default();
    w.u64(3).u64(10).u32(4).u32(0).bytes(&cmds.0);
    s.handle(CB_COMMIT, &w.0, None);
    let (op, p) = rx.recv_timeout(std::time::Duration::from_secs(10)).map_err(err("completion"))?;
    let mut r = Rd::new(&p);
    let (cb, status, error) = (r.u64(), r.u32(), r.u32());
    println!("completion: op {op} cb {cb} status {status} error {error}");
    if status != 4 {
        return Err("command buffer failed".into());
    }
    let px = &app[LEN..LEN + 4];
    println!("cleared texel via memfd: {px:?}");
    // the device rounds the clear colour its own way (metal2vulkan-degrade-device-color-conversion): +-1 per channel
    if px.iter().zip([64u8, 128, 191, 255]).any(|(&g, w)| g.abs_diff(w) > 1) {
        return Err(format!("texel {px:?}"));
    }
    if app[LEN - 16..LEN] != app[0..16] {
        return Err("buffer copy not visible".into());
    }
    let mut w = Wr::default();
    w.u64(4);
    let v = u64::from_le_bytes(s.handle(EVENT_GET, &w.0, None).unwrap()[..8].try_into().unwrap());
    println!("event value: {v}");
    if v != 7 {
        return Err("event".into());
    }
    // replaceRegion / getBytes round trip on the private texture
    let src: Vec<u8> = (0..16 * 4).map(|i| i as u8).collect();
    let mut w = Wr::default();
    w.u64(2).u64(8).u64(8).u64(0).u64(4).u64(4).u64(1).u32(0).u32(0).u64(16).u64(64).u64(64).bytes(&src);
    s.handle(TEX_REPLACE, &w.0, None);
    let mut w = Wr::default();
    w.u64(2).u64(8).u64(8).u64(0).u64(4).u64(4).u64(1).u32(0).u32(0).u64(16).u64(64).u64(64);
    let rep = s.handle(TEX_GETBYTES, &w.0, None).unwrap();
    if rep[16..] != src[..] {
        return Err(format!("getBytes {:?}", &rep[16..32]));
    }
    println!("replaceRegion/getBytes round trip ok");

    // x86Sim Speed 1c: IOSurface row pitch must survive VRAM copy-back.
    // Arm64 home is 1206 wide: tight rows are 4824 bytes, IOSurface/ring stride is 4864 (64-byte
    // aligned). A write that uses width*4 into that buffer shows as thin diagonal lines when the
    // ring is read with the real stride (pad/4 = 10 px of shift per row). The x86 device is 1179
    // wide (4716 tight vs 4736 aligned): same class of bug, smaller pad. This probe uses the arm64
    // sizes and checks every row's content and that the 40-byte pad is untouched.
    {
        const W: u64 = 1206;
        const H: u64 = 900; // >= VRAM_MIN_PIXELS (1e6) so the VRAM proxy path runs
        const BPR: u64 = 4864; // align64(1206*4)
        const TIGHT: u64 = W * 4;
        const PAD: u64 = BPR - TIGHT; // 40
        assert_eq!(PAD, 40);
        let bytes = (BPR * H) as usize;
        let memfd = unsafe { libc::memfd_create(c"stride".as_ptr(), 0) };
        unsafe { libc::ftruncate(memfd, bytes as i64) };
        let base = unsafe { libc::mmap(std::ptr::null_mut(), bytes, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, memfd, 0) } as *mut u8;
        let surf = unsafe { std::slice::from_raw_parts_mut(base, bytes) };
        surf.fill(0xCD);
        let mut w = Wr::default();
        w.u64(0x101).u64(bytes as u64).u64(0).u64(0).u32(1).u32(1);
        let rep = s.handle(BUF_NEW, &w.0, Some(unsafe { OwnedFd::from_raw_fd(libc::dup(memfd)) })).unwrap();
        if Rd::new(&rep).u32() != 0 {
            return Err("stride BUF_NEW failed".into());
        }
        // TEX_NEW_BUF: id, buffer, texdesc, offset, bytesPerRow, iosurface=1, planar=0
        // BGRA8Unorm=80, Type2D=2, Shared=0, usage RenderTarget|ShaderRead = 0x4|0x1
        let mut w = Wr::default();
        w.u64(0x102).u64(0x101).u32(2).u32(80).u64(W).u64(H).u64(1).u32(1).u32(1).u64(1).u64(0).u64(0x4 | 0x1).u32(0x05040302).u32(1).u64(0).u64(BPR).u32(1).u32(0);
        let rep = s.handle(TEX_NEW_BUF, &w.0, None).unwrap();
        if rep[0] != 0 {
            return Err(format!("stride TEX_NEW_BUF failed: {:?}", &rep[..4.min(rep.len())]));
        }
        if !s.proxies.contains_key(&0x102) {
            return Err("stride: expected VRAM proxy for 1206x900 IOSurface render target".into());
        }
        let mut w = Wr::default();
        w.u64(0x103);
        s.handle(QUEUE_NEW, &w.0, None);
        // Clear the (proxied) texture to opaque red in BGRA = (0, 0, 255, 255)
        let mut pass = Wr::default();
        for i in 0..MAX_COLOR {
            pass.u64(if i == 0 { 0x102 } else { 0 }).u32(0).u32(0).u32(0).u32(2).u32(1).u32(0);
            pass.f64(1.0).f64(0.0).f64(0.0).f64(1.0).u64(0).u32(0).u32(0);
        }
        for _ in 0..2 {
            pass.u64(0).u32(0).u32(0).u32(0).u32(0).u32(0).u32(0).f64(0.0).f64(0.0).f64(0.0).f64(0.0).u64(0).u32(0).u32(0);
        }
        pass.u64(W).u64(H).u64(0).u64(1);
        let mut cmds = Wr::default();
        cmds.u32(C_RENDER_PASS).u32(pass.0.len() as u32).bytes(&pass.0);
        let mut w = Wr::default();
        w.u64(0x103).u64(0x11).u32(1).u32(0).bytes(&cmds.0);
        s.handle(CB_COMMIT, &w.0, None);
        let (op, p) = rx.recv_timeout(std::time::Duration::from_secs(30)).map_err(err("stride completion"))?;
        let mut r = Rd::new(&p);
        let (cb, status, error) = (r.u64(), r.u32(), r.u32());
        println!("stride completion: op {op} cb {cb} status {status} error {error}");
        if status != 4 {
            return Err("stride command buffer failed".into());
        }
        let mut bad_px = 0u64;
        let mut bad_pad = 0u64;
        for y in 0..H {
            let row = (y * BPR) as usize;
            for x in 0..W {
                let o = row + (x * 4) as usize;
                let px = [surf[o], surf[o + 1], surf[o + 2], surf[o + 3]];
                // BGRA clear red; allow +-1 on the converted channel
                if px[0] > 1 || px[1] > 1 || px[2] < 254 || px[3] < 254 {
                    bad_px += 1;
                    if bad_px <= 3 {
                        println!("stride bad texel ({x},{y}) BGRA={px:?}");
                    }
                }
            }
            for p in 0..PAD {
                if surf[row + TIGHT as usize + p as usize] != 0xCD {
                    bad_pad += 1;
                }
            }
        }
        println!("stride 1206x{H} bpr {BPR}: {bad_px} wrong texels, {bad_pad} pad bytes overwritten (want 0, 0)");
        if bad_px != 0 || bad_pad != 0 {
            return Err(format!("stride mismatch: {bad_px} wrong texels, {bad_pad} pad bytes clobbered (tight write into padded IOSurface)"));
        }
        unsafe {
            libc::munmap(base.cast(), bytes);
            libc::close(memfd);
        }
        println!("IOSurface VRAM copy-back stride 1206/4864 ok");
    }
    // A sampled-only IOSurface texture (a layer's backing store) is kept in VRAM: what the GPU reads of it follows
    // the guest's CPU writes to the surface, at the next command buffer that reads it and through getBytes
    {
        const W: u64 = 1024;
        const H: u64 = 1024;
        const BPR: u64 = W * 4;
        let bytes = (BPR * H) as usize;
        let memfd = unsafe { libc::memfd_create(c"sampled".as_ptr(), 0) };
        unsafe { libc::ftruncate(memfd, bytes as i64) };
        let base = unsafe { libc::mmap(std::ptr::null_mut(), bytes, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, memfd, 0) } as *mut u8;
        let surf = unsafe { std::slice::from_raw_parts_mut(base, bytes) };
        surf.fill(0x11);
        let mut w = Wr::default();
        w.u64(0x201).u64(bytes as u64).u64(0).u64(0).u32(1).u32(1);
        s.handle(BUF_NEW, &w.0, Some(unsafe { OwnedFd::from_raw_fd(libc::dup(memfd)) }));
        let mut w = Wr::default();
        w.u64(0x203).u64(bytes as u64).u64(0).u64(0).u32(0).u32(0);
        s.handle(BUF_NEW, &w.0, None);
        // usage ShaderRead only
        let mut w = Wr::default();
        w.u64(0x202).u64(0x201).u32(2).u32(80).u64(W).u64(H).u64(1).u32(1).u32(1).u64(1).u64(0).u64(0x1).u32(0x05040302).u32(1).u64(0).u64(BPR).u32(1).u32(0);
        let rep = s.handle(TEX_NEW_BUF, &w.0, None).unwrap();
        if rep[0] != 0 {
            return Err("sampled TEX_NEW_BUF failed".into());
        }
        if !s.proxies.get(&0x202).is_some_and(|p| p.host_written) {
            return Err("sampled: expected a host-written VRAM proxy for a 1024x1024 sampled IOSurface".into());
        }
        // the GPU reads the texture: copied whole into buffer 0x203
        let read_back = |s: &mut State, cb: u64| -> Res<u8> {
            let mut body = Wr::default();
            body.u64(0x202).u32(0).u32(0).u64(0).u64(0).u64(0).u64(W).u64(H).u64(1).u64(0x203).u64(0).u64(BPR).u64(BPR * H);
            let mut cmds = Wr::default();
            cmds.u32(C_COPY_TB).u32(body.0.len() as u32).bytes(&body.0);
            let mut w = Wr::default();
            w.u64(0x103).u64(cb).u32(1).u32(0).bytes(&cmds.0);
            s.handle(CB_COMMIT, &w.0, None);
            let (_, p) = rx.recv_timeout(std::time::Duration::from_secs(30)).map_err(err("sampled completion"))?;
            let mut r = Rd::new(&p);
            let (_, status) = (r.u64(), r.u32());
            if status != 4 {
                return Err("sampled command buffer failed".into());
            }
            let c = s.buf(0x203)?.contents().ok_or("no contents")?;
            // SAFETY: inside the buffer's `bytes`.
            Ok(unsafe { *c.as_ptr().add(bytes / 2 + 5) })
        };
        let first = read_back(&mut s, 0x21)?;
        surf[bytes / 2..bytes / 2 + 16].fill(0x22);
        let changed = read_back(&mut s, 0x22)?;
        let unchanged = read_back(&mut s, 0x23)?;
        let changes = s.proxies.get(&0x202).map(|p| p.changes.get());
        surf[bytes / 2..bytes / 2 + 16].fill(0x33);
        let mut w = Wr::default();
        w.u64(0x202).u64(0).u64(H / 2).u64(0).u64(4).u64(1).u64(1).u32(0).u32(0).u64(16).u64(16).u64(16);
        let got = s.handle(TEX_GETBYTES, &w.0, None).unwrap();
        println!("sampled surface: read {first:#x}, after a CPU write {changed:#x}, again {unchanged:#x} (changes in a row {changes:?}), getBytes after another {:#x}", got[16 + 5]);
        if (first, changed, unchanged, changes, got[16 + 5]) != (0x11, 0x22, 0x22, Some(0), 0x33) {
            return Err("sampled surface: the VRAM texture does not follow the surface's bytes".into());
        }
        // reached only through an argument buffer or a heap (C_TOUCH, no command naming it): refreshed all the same
        // (the hash taken at that commit is the surface's new one, and a later read sees the bytes without another)
        surf[bytes / 2..bytes / 2 + 16].fill(0x44);
        let mut x = Wr::default();
        x.u32(1).u32(0).u64(0x202);
        let mut cmds = Wr::default();
        cmds.u32(C_TOUCH).u32(x.0.len() as u32).bytes(&x.0);
        let mut w = Wr::default();
        w.u64(0x103).u64(0x26).u32(1).u32(0).bytes(&cmds.0);
        s.handle(CB_COMMIT, &w.0, None);
        let (_, p) = rx.recv_timeout(std::time::Duration::from_secs(30)).map_err(err("touch completion"))?;
        let status = Rd::new(&p[8..]).u32();
        let hashed = s.proxies.get(&0x202).and_then(|p| p.hash.get()) == Some(bytes_hash(surf));
        let after = read_back(&mut s, 0x27)?;
        println!("sampled surface reached only through C_TOUCH: status {status}, refreshed at that commit {hashed}, then reads {after:#x}");
        if status != 4 || !hashed || after != 0x44 {
            return Err("sampled surface reached through C_TOUCH: not refreshed".into());
        }
        // a render target made over the same surface later cannot share the sampled texture (no RenderTarget usage,
        // the runtime refuses the pass): it draws into the surface, and the sampled texture then shows what it drew
        let mut w = Wr::default();
        w.u64(0x204).u64(0x201).u32(2).u32(80).u64(W).u64(H).u64(1).u32(1).u32(1).u64(1).u64(0).u64(0x4 | 0x1).u32(0x05040302).u32(1).u64(0).u64(BPR).u32(1).u32(0);
        if s.handle(TEX_NEW_BUF, &w.0, None).unwrap()[0] != 0 {
            return Err("render target over the sampled surface: TEX_NEW_BUF failed".into());
        }
        let mut pass = Wr::default();
        for i in 0..MAX_COLOR {
            pass.u64(if i == 0 { 0x204 } else { 0 }).u32(0).u32(0).u32(0).u32(2).u32(1).u32(0);
            pass.f64(0.0).f64(1.0).f64(0.0).f64(1.0).u64(0).u32(0).u32(0);
        }
        for _ in 0..2 {
            pass.u64(0).u32(0).u32(0).u32(0).u32(0).u32(0).u32(0).f64(0.0).f64(0.0).f64(0.0).f64(0.0).u64(0).u32(0).u32(0);
        }
        pass.u64(W).u64(H).u64(0).u64(1);
        let mut cmds = Wr::default();
        cmds.u32(C_RENDER_PASS).u32(pass.0.len() as u32).bytes(&pass.0);
        let mut w = Wr::default();
        w.u64(0x103).u64(0x24).u32(1).u32(0).bytes(&cmds.0);
        s.handle(CB_COMMIT, &w.0, None);
        let (_, p) = rx.recv_timeout(std::time::Duration::from_secs(30)).map_err(err("render target completion"))?;
        let status = Rd::new(&p[8..]).u32();
        // a green clear: the byte read back (byte 1 of a BGRA texel) is 255
        let drawn = read_back(&mut s, 0x25)?;
        println!("render target over the sampled surface: status {status}, the sampled texture reads {drawn:#x} where it drew");
        if status != 4 || drawn < 0xfe {
            return Err("render target over a sampled surface: not drawn, or not seen by the sampled texture".into());
        }
        for id in [0x204u64, 0x202, 0x203, 0x201] {
            let mut w = Wr::default();
            w.u64(id);
            s.handle(OBJ_DEL, &w.0, None);
        }
        unsafe {
            libc::munmap(base.cast(), bytes);
            libc::close(memfd);
        }
        println!("IOSurface sampled texture refresh ok");
    }
    selftest_mirror_merge(device)?;
    selftest_mirror_overlap(device)?;
    selftest_shared_samplers(device, &mut s)
}

/// x86Sim (PR #351): a mirror copied back after a command buffer (`Mirror::to_host`) brings back what the GPU wrote
/// and keeps what the guest's CPU wrote to the pages while the command buffer ran, in other cache lines, in the same
/// cache line as a GPU write, and in a last line shorter than 64 bytes. The command buffer waits on an event the
/// test signals after its CPU writes, so they land between the copy to the GPU and the copy back.
fn selftest_mirror_merge(device: &Device) -> Res<()> {
    const LEN: usize = 4096 + 20;
    // (start, end) of what each side writes; the GPU's fills are 4-byte aligned, as vkCmdFillBuffer needs
    const GPU: [(usize, usize); 3] = [(64, 80), (1024, 2048), (4100, LEN)];
    const CPU: [(usize, usize, u8); 3] = [(80, 96, 0x22), (3001, 3010, 0x33), (4096, 4100, 0x44)];
    let (tx, rx) = std::sync::mpsc::channel::<(u32, Vec<u8>)>();
    let tx = Mutex::new(tx);
    let mut s = State::new(
        device.clone(),
        Arc::new(move |op, _, p| {
            let _ = tx.lock().unwrap().send((op, p));
        }),
    )?;
    s.no_import = true;
    s.handle(HELLO, &[], None);
    // SAFETY: plain syscalls; the mapping is unmapped below.
    let memfd = unsafe { libc::memfd_create(c"merge".as_ptr(), 0) };
    unsafe { libc::ftruncate(memfd, LEN as i64) };
    let base = unsafe { libc::mmap(std::ptr::null_mut(), LEN, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, memfd, 0) } as *mut u8;
    let host = |i: usize| unsafe { std::ptr::read_volatile(base.add(i)) };
    let set = |a: usize, b: usize, v: u8| (a..b).for_each(|i| unsafe { std::ptr::write_volatile(base.add(i), v) });
    set(0, LEN, 0x11);
    let mut w = Wr::default();
    w.u64(0x301).u64(LEN as u64).u64(0).u64(0).u32(1).u32(1);
    // SAFETY: a dup of the memfd, owned by the handler.
    let rep = s.handle(BUF_NEW, &w.0, Some(unsafe { OwnedFd::from_raw_fd(libc::dup(memfd)) })).unwrap();
    if Rd::new(&rep).i32() != 0 || !s.mirrors.contains_key(&0x301) {
        return Err("mirror merge: BUF_NEW did not make a mirror".into());
    }
    let mut w = Wr::default();
    w.u64(0x302);
    s.handle(QUEUE_NEW, &w.0, None);
    let mut w = Wr::default();
    w.u64(0x303).u32(1).u32(0);
    s.handle(EVENT_NEW, &w.0, None);
    let mut cmds = Wr::default();
    let mut wt = Wr::default();
    wt.u64(0x303).u64(1);
    cmds.u32(C_WAIT).u32(wt.0.len() as u32).bytes(&wt.0);
    for (a, b) in GPU {
        let mut f = Wr::default();
        f.u64(0x301).u64(a as u64).u64((b - a) as u64).u32(0xAA);
        cmds.u32(C_FILL).u32(f.0.len() as u32).bytes(&f.0);
    }
    let mut w = Wr::default();
    w.u64(0x302).u64(0x304).u32(1 + GPU.len() as u32).u32(0).bytes(&cmds.0);
    s.handle(CB_COMMIT, &w.0, None);
    for (a, b, v) in CPU {
        set(a, b, v);
    }
    let mut w = Wr::default();
    w.u64(0x303).u64(1);
    s.handle(EVENT_SET, &w.0, None);
    let (_, p) = rx.recv_timeout(std::time::Duration::from_secs(20)).map_err(err("mirror merge completion"))?;
    let mut r = Rd::new(&p);
    let (_, status) = (r.u64(), r.u32());
    let (mut lost_gpu, mut lost_cpu, mut other) = (0, 0, 0);
    for i in 0..LEN {
        let (g, c) = (GPU.iter().any(|&(a, b)| (a..b).contains(&i)), CPU.iter().find(|&&(a, b, _)| (a..b).contains(&i)));
        match (g, c) {
            (true, _) if host(i) != 0xAA => lost_gpu += 1,
            (false, Some(&(_, _, v))) if host(i) != v => lost_cpu += 1,
            (false, None) if host(i) != 0x11 => other += 1,
            _ => {}
        }
    }
    unsafe {
        libc::munmap(base.cast(), LEN);
        libc::close(memfd);
    }
    // MTLVK_MIRROR_CHANGED=0 copies the whole mirror back, over the CPU's writes: they are lost there
    println!("mirror merge: status {status}, GPU bytes lost {lost_gpu}, CPU bytes lost {lost_cpu}{}, others changed {other}", if *MIRROR_CHANGED { "" } else { " (expected: MTLVK_MIRROR_CHANGED=0)" });
    let lost_cpu = if *MIRROR_CHANGED { lost_cpu } else { 0 };
    if status != 4 || lost_gpu + lost_cpu + other != 0 {
        return Err(format!("mirror merge: status {status}, {lost_gpu} GPU bytes and {lost_cpu} CPU bytes lost, {other} others changed"));
    }
    Ok(())
}

/// x86Sim (#733): two command buffers that write one mirror, the second committed after the first's GPU write and
/// before its copy back (it waits on an event the test signals last), both bring their bytes back: the second's copy
/// to the GPU stores only what the CPU changed and leaves the first's write in the GPU's copy.
fn selftest_mirror_overlap(device: &Device) -> Res<()> {
    const LEN: usize = 8192;
    const A: (usize, usize) = (1024, 2048);
    const B: (usize, usize) = (5120, 6144);
    let (tx, rx) = std::sync::mpsc::channel::<(u32, Vec<u8>)>();
    let tx = Mutex::new(tx);
    let mut s = State::new(
        device.clone(),
        Arc::new(move |op, _, p| {
            let _ = tx.lock().unwrap().send((op, p));
        }),
    )?;
    s.no_import = true;
    s.handle(HELLO, &[], None);
    // SAFETY: plain syscalls; the mapping is unmapped below.
    let memfd = unsafe { libc::memfd_create(c"overlap".as_ptr(), 0) };
    unsafe { libc::ftruncate(memfd, LEN as i64) };
    let base = unsafe { libc::mmap(std::ptr::null_mut(), LEN, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, memfd, 0) } as *mut u8;
    let host = |i: usize| unsafe { std::ptr::read_volatile(base.add(i)) };
    (0..LEN).for_each(|i| unsafe { std::ptr::write_volatile(base.add(i), 0x11) });
    let mut w = Wr::default();
    w.u64(0x311).u64(LEN as u64).u64(0).u64(0).u32(1).u32(1);
    // SAFETY: a dup of the memfd, owned by the handler.
    let rep = s.handle(BUF_NEW, &w.0, Some(unsafe { OwnedFd::from_raw_fd(libc::dup(memfd)) })).unwrap();
    if Rd::new(&rep).i32() != 0 || !s.mirrors.contains_key(&0x311) {
        return Err("mirror overlap: BUF_NEW did not make a mirror".into());
    }
    let mut w = Wr::default();
    w.u64(0x312);
    s.handle(QUEUE_NEW, &w.0, None);
    for e in [0x313u64, 0x314] {
        let mut w = Wr::default();
        w.u64(e).u32(1).u32(0);
        s.handle(EVENT_NEW, &w.0, None);
    }
    let fill = |cmds: &mut Wr, (a, b): (usize, usize), v: u32| {
        let mut f = Wr::default();
        f.u64(0x311).u64(a as u64).u64((b - a) as u64).u32(v);
        cmds.u32(C_FILL).u32(f.0.len() as u32).bytes(&f.0);
    };
    let event = |cmds: &mut Wr, kind: u32, e: u64| {
        let mut ev = Wr::default();
        ev.u64(e).u64(1);
        cmds.u32(kind).u32(ev.0.len() as u32).bytes(&ev.0);
    };
    // the first: fill A, say so (0x314), wait for the test (0x313)
    let mut cmds = Wr::default();
    fill(&mut cmds, A, 0xAAAA_AAAA);
    event(&mut cmds, C_SIGNAL, 0x314);
    event(&mut cmds, C_WAIT, 0x313);
    let mut w = Wr::default();
    w.u64(0x312).u64(0x315).u32(3).u32(0).bytes(&cmds.0);
    s.handle(CB_COMMIT, &w.0, None);
    let t0 = std::time::Instant::now();
    loop {
        let mut w = Wr::default();
        w.u64(0x314);
        if u64::from_le_bytes(s.handle(EVENT_GET, &w.0, None).unwrap()[..8].try_into().unwrap()) == 1 {
            break;
        }
        if t0.elapsed() > std::time::Duration::from_secs(20) {
            return Err("mirror overlap: the first command buffer's fill never ran".into());
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    // the second: fill B, committed while the first holds A in the GPU's copy only
    let mut cmds = Wr::default();
    fill(&mut cmds, B, 0xBBBB_BBBB);
    let mut w = Wr::default();
    w.u64(0x312).u64(0x316).u32(1).u32(0).bytes(&cmds.0);
    s.handle(CB_COMMIT, &w.0, None);
    let mut w = Wr::default();
    w.u64(0x313).u64(1);
    s.handle(EVENT_SET, &w.0, None);
    let mut statuses = Vec::new();
    for _ in 0..2 {
        let (_, p) = rx.recv_timeout(std::time::Duration::from_secs(20)).map_err(err("mirror overlap completion"))?;
        let mut r = Rd::new(&p);
        statuses.push((r.u64(), r.u32()).1);
    }
    let lost = |(a, b): (usize, usize), v: u8| (a..b).filter(|&i| host(i) != v).count();
    let (lost_a, lost_b) = (lost(A, 0xAA), lost(B, 0xBB));
    let other = (0..LEN).filter(|&i| !(A.0..A.1).contains(&i) && !(B.0..B.1).contains(&i) && host(i) != 0x11).count();
    unsafe {
        libc::munmap(base.cast(), LEN);
        libc::close(memfd);
    }
    println!("mirror overlap: statuses {statuses:?}, first's bytes lost {lost_a}, second's lost {lost_b}, others changed {other}");
    if statuses.iter().any(|&st| st != 4) || lost_a + lost_b + other != 0 {
        return Err(format!("mirror overlap: statuses {statuses:?}, {lost_a} of the first's and {lost_b} of the second's bytes lost, {other} others changed"));
    }
    Ok(())
}

/// x86Sim (issue #295): sampler objects of one descriptor share one state and index, on one connection and across
/// two; a descriptor that differs in anything the GPU reads (here the LOD clamp) has its own; the state goes with its
/// last object, and a connection's end gives back what its objects held.
fn selftest_shared_samplers(device: &Device, s: &mut State) -> Res<()> {
    let sampler = |s: &mut State, id: u64, lod_max: f32| -> Res<u64> {
        let mut w = Wr::default();
        w.u64(id).u32(1).u32(1).u32(0).u32(0).u32(0).u32(0).u32(0).u32(1).bytes(&0f32.to_le_bytes()).bytes(&lod_max.to_le_bytes()).u32(0).u32(1).u32(0).u32(0);
        let rep = s.handle(SAMPLER_NEW, &w.0, None).ok_or("no SAMPLER_NEW reply")?;
        let mut r = Rd::new(&rep);
        let (st, _) = (r.u32() as i32, r.u32());
        if st != 0 {
            return Err(format!("SAMPLER_NEW {id:#x} failed"));
        }
        Ok(r.u64())
    };
    let del = |s: &mut State, id: u64| {
        let mut w = Wr::default();
        w.u64(id);
        s.handle(OBJ_DEL, &w.0, None);
    };
    let base = index_use();
    let (a, b, c) = (sampler(s, 900, 8.0)?, sampler(s, 901, 8.0)?, sampler(s, 902, 4.0)?);
    let mut other = State::new(device.clone(), Arc::new(|_, _, _| {}))?;
    let d = sampler(&mut other, 900, 8.0)?;
    let now = index_use();
    println!("shared samplers: ids {a:#x} {b:#x} {c:#x} {d:#x}; {now}");
    if a != b || a != d || a == c {
        return Err("equal sampler descriptors do not share one state, or different ones do".into());
    }
    if now.sampler_used != base.sampler_used + 2 || now.sampler_objects != base.sampler_objects + 4 || now.sampler_states != base.sampler_states + 2 {
        return Err(format!("shared samplers: {base} before, {now} after four objects of two descriptors"));
    }
    del(s, 900);
    del(s, 901);
    if index_use().sampler_states != base.sampler_states + 2 {
        return Err("a shared sampler state went while another connection's object held it".into());
    }
    drop(other);
    del(s, 902);
    let end = index_use();
    if (end.sampler_used, end.sampler_objects, end.sampler_states) != (base.sampler_used, base.sampler_objects, base.sampler_states) {
        return Err(format!("shared samplers not given back: {base} before, {end} after"));
    }
    println!("shared samplers: given back ({end})");
    Ok(())
}

/// Stage 4 on this GPU through the handlers: library, functions (with constants), pipelines, compute
/// dispatches over memfd-imported buffers, setBytes, threadgroup memory, a buffer of GPU addresses.
pub fn selftest_compute(device: &Device, metallib: &[u8]) -> Res<()> {
    let (tx, rx) = std::sync::mpsc::channel::<(u32, Vec<u8>)>();
    let tx = Mutex::new(tx);
    let mut s = State::new(
        device.clone(),
        Arc::new(move |op, _, p| {
            let _ = tx.lock().unwrap().send((op, p));
        }),
    )?;
    s.log = true;
    let mut w = Wr::default();
    w.u64(100).u64(metallib.len() as u64).bytes(metallib);
    let rep = s.handle(LIB_NEW, &w.0, None).unwrap();
    if rep[0..4] != [0, 0, 0, 0] {
        return Err("LIB_NEW failed".into());
    }
    let func = |s: &mut State, id: u64, name: &str, consts: &[(u32, u32, Vec<u8>)]| -> Res<()> {
        let mut w = Wr::default();
        w.u64(id).u64(100).u32(name.len() as u32).u32(consts.len() as u32).bytes(name.as_bytes());
        for (i, t, b) in consts {
            w.u32(*i).u32(*t).u32(b.len() as u32).u32(0).bytes(b);
        }
        let rep = s.handle(FUNC_NEW, &w.0, None).unwrap();
        if rep[0..4] != [0, 0, 0, 0] {
            return Err(format!("FUNC_NEW {name}"));
        }
        let mut w = Wr::default();
        w.u64(id + 1).u64(id).u32(0).u32(0);
        let rep = s.handle(CPS_NEW, &w.0, None).unwrap();
        let mut r = Rd::new(&rep);
        let (st, tew, max) = (r.u32(), r.u32(), r.u32());
        println!("pipeline {name}: status {st} threadExecutionWidth {tew} maxTotalThreadsPerThreadgroup {max}");
        if st != 0 {
            Err(format!("CPS_NEW {name}"))
        } else {
            Ok(())
        }
    };
    func(&mut s, 200, "vadd", &[])?;
    // MTLDataTypeFloat = 3, Bool = 53, Int = 29
    func(&mut s, 210, "fconst", &[(0, 3, 2.5f32.to_le_bytes().to_vec()), (1, 53, vec![1]), (2, 29, 3i32.to_le_bytes().to_vec())])?;
    func(&mut s, 220, "reduce_sum", &[])?;
    func(&mut s, 230, "via_ptr", &[])?;

    const N: usize = 1024;
    let mk = |s: &mut State, id: u64, n: usize, init: &dyn Fn(usize) -> f32| -> Res<&'static mut [f32]> {
        // SAFETY: plain syscalls; the mapping is leaked for the test.
        let fd = unsafe { libc::memfd_create(c"selftest".as_ptr(), 0) };
        unsafe { libc::ftruncate(fd, (n * 4) as i64) };
        let p = unsafe { libc::mmap(std::ptr::null_mut(), n * 4, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, fd, 0) } as *mut f32;
        let v = unsafe { std::slice::from_raw_parts_mut(p, n) };
        for (i, x) in v.iter_mut().enumerate() {
            *x = init(i);
        }
        let mut w = Wr::default();
        w.u64(id).u64((n * 4) as u64).u64(0).u64(0).u32(1).u32(1);
        let rep = s.handle(BUF_NEW, &w.0, Some(unsafe { OwnedFd::from_raw_fd(fd) })).unwrap();
        if rep[0..4] != [0, 0, 0, 0] {
            return Err("BUF_NEW".into());
        }
        Ok(v)
    };
    let a = mk(&mut s, 301, N, &|i| i as f32)?;
    let b = mk(&mut s, 302, N, &|i| 2.0 * i as f32)?;
    let c = mk(&mut s, 303, N, &|_| -1.0)?;
    let d = mk(&mut s, 304, N, &|_| -1.0)?;
    let e = mk(&mut s, 306, N, &|_| -1.0)?;
    let gpu_of = |s: &State, id: u64| s.buf(id).unwrap().gpu_address();
    let mut w = Wr::default();
    w.u64(400);
    s.handle(QUEUE_NEW, &w.0, None);

    let mut cmds = Wr::default();
    let mut n = 0u32;
    let mut cmd = |k: u32, body: &Wr| {
        cmds.u32(k).u32(body.0.len() as u32).bytes(&body.0);
        n += 1;
    };
    let mut x = Wr::default();
    x.u32(0).u32(0);
    cmd(C_CS_BEGIN, &x);
    let mut x = Wr::default();
    x.u64(201);
    cmd(C_CS_PIPELINE, &x);
    for (i, id) in [301u64, 302, 303].iter().enumerate() {
        let mut x = Wr::default();
        x.u64(*id).u64(0).u32(i as u32).u32(0);
        cmd(C_CS_BUFFER, &x);
    }
    let mut x = Wr::default();
    x.u32(0).u32(0).u64(N as u64).u64(1).u64(1).u64(64).u64(1).u64(1);
    cmd(C_CS_DISPATCH, &x);
    // fconst: d = -(a * 2.5 + 3)
    let mut x = Wr::default();
    x.u64(211);
    cmd(C_CS_PIPELINE, &x);
    let mut x = Wr::default();
    x.u64(301).u64(0).u32(0).u32(0);
    cmd(C_CS_BUFFER, &x);
    let mut x = Wr::default();
    x.u64(304).u64(0).u32(1).u32(0);
    cmd(C_CS_BUFFER, &x);
    let mut x = Wr::default();
    x.u32(0).u32(0).u64(N as u64).u64(1).u64(1).u64(64).u64(1).u64(1);
    cmd(C_CS_DISPATCH, &x);
    // via_ptr through setBytes: {src = gpu(a), dst = gpu(e), count}
    let mut x = Wr::default();
    x.u64(231);
    cmd(C_CS_PIPELINE, &x);
    let mut ptrs = Wr::default();
    ptrs.u64(gpu_of(&s, 301)).u64(gpu_of(&s, 306)).u32(N as u32).u32(0);
    let mut x = Wr::default();
    x.u32(0).u32(ptrs.0.len() as u32).bytes(&ptrs.0);
    cmd(C_CS_BYTES, &x);
    for (id, usage) in [(301u64, 1u32), (306, 2)] {
        let mut x = Wr::default();
        x.u64(id).u32(usage).u32(0);
        cmd(C_CS_USE, &x);
    }
    let mut x = Wr::default();
    x.u32(0).u32(0).u64(N as u64).u64(1).u64(1).u64(64).u64(1).u64(1);
    cmd(C_CS_DISPATCH, &x);
    cmd(C_CS_END, &Wr::default());
    let mut w = Wr::default();
    w.u64(400).u64(500).u32(n).u32(0).bytes(&cmds.0);
    s.handle(CB_COMMIT, &w.0, None);
    let (_, p) = rx.recv_timeout(std::time::Duration::from_secs(20)).map_err(err("completion"))?;
    let mut r = Rd::new(&p);
    let (_, status) = (r.u64(), r.u32());
    if status != 4 {
        return Err(format!("compute command buffer status {status}"));
    }
    let bad_add = (0..N).filter(|&i| c[i] != a[i] + b[i]).count();
    let bad_fc = (0..N).filter(|&i| d[i] != -(a[i] * 2.5 + 3.0)).count();
    let bad_ptr = (0..N).filter(|&i| e[i] != a[i] * 2.0 + 1.0).count();
    println!("vadd: {bad_add} wrong; fconst: {bad_fc} wrong (d[1] = {}); via_ptr: {bad_ptr} wrong (e[1] = {})", d[1], e[1]);
    if bad_add + bad_fc + bad_ptr != 0 {
        return Err("compute results".into());
    }

    // x86Sim (issue #197): sample_tex copies a texture's first 4x4 texels into a buffer through a sampler (nearest,
    // clamped to the edge), after an optional render pass in the same command buffer.
    func(&mut s, 240, "sample_tex", &[])?;
    let mut w = Wr::default();
    w.u64(600).u32(0).u32(0).u32(0).u32(0).u32(0).u32(0).u32(0).u32(1).bytes(&0f32.to_le_bytes()).bytes(&f32::MAX.to_le_bytes()).u32(0).u32(1).u32(0);
    if s.handle(SAMPLER_NEW, &w.0, None).unwrap()[0..4] != [0, 0, 0, 0] {
        return Err("SAMPLER_NEW failed".into());
    }
    let sample = |s: &mut State, pass: Option<&Wr>, tex: u64, out: u64, cb: u64| -> Res<()> {
        let mut cmds = Wr::default();
        let mut n = 0u32;
        let mut cmd = |k: u32, body: &Wr| {
            cmds.u32(k).u32(body.0.len() as u32).bytes(&body.0);
            n += 1;
        };
        if let Some(pass) = pass {
            cmd(C_RENDER_PASS, pass);
        }
        let mut x = Wr::default();
        x.u32(0).u32(0);
        cmd(C_CS_BEGIN, &x);
        let mut x = Wr::default();
        x.u64(241);
        cmd(C_CS_PIPELINE, &x);
        let mut x = Wr::default();
        x.u64(tex).u32(0).u32(0);
        cmd(C_CS_TEXTURE, &x);
        let mut x = Wr::default();
        x.u64(600).u32(0).u32(0).bytes(&0f32.to_le_bytes()).bytes(&0f32.to_le_bytes());
        cmd(C_CS_SAMPLER, &x);
        let mut x = Wr::default();
        x.u64(out).u64(0).u32(0).u32(0);
        cmd(C_CS_BUFFER, &x);
        let mut x = Wr::default();
        x.u32(0).u32(0).u64(4).u64(4).u64(1).u64(4).u64(4).u64(1);
        cmd(C_CS_DISPATCH, &x);
        cmd(C_CS_END, &Wr::default());
        let mut w = Wr::default();
        w.u64(400).u64(cb).u32(n).u32(0).bytes(&cmds.0);
        s.handle(CB_COMMIT, &w.0, None);
        let (_, p) = rx.recv_timeout(std::time::Duration::from_secs(20)).map_err(err("completion"))?;
        let mut r = Rd::new(&p);
        let (_, status) = (r.u64(), r.u32());
        if status != 4 {
            Err(format!("sample_tex command buffer {cb} status {status}"))
        } else {
            Ok(())
        }
    };
    // the 4x4 texels sample_tex wrote for a texture `width` wide that are not `want` (to 1/255)
    let wrong = |out: &[f32], width: usize, want: [f32; 4]| -> usize { (0..16).filter(|i| (0..4).any(|c| (out[((i / 4) * width + i % 4) * 4 + c] - want[c]).abs() > 1.0 / 255.0)).count() };

    // A texture made with a swizzle is read through it: RGBA8Unorm texels (0.2, 0.4, 0.8, 1) through
    // [blue, one, red, alpha] (MTLTextureSwizzle: zero 0, one 1, red 2, green 3, blue 4, alpha 5).
    let mut w = Wr::default();
    w.u64(610).u32(2).u32(70).u64(4).u64(4).u64(1).u32(1).u32(1).u64(1).u64(0x20).u64(0x1).u32(4 | 1 << 8 | 2 << 16 | 5 << 24).u32(1);
    if s.handle(TEX_NEW, &w.0, None).unwrap()[0] != 0 {
        return Err("swizzle TEX_NEW failed".into());
    }
    let mut w = Wr::default();
    w.u64(610).u64(0).u64(0).u64(0).u64(4).u64(4).u64(1).u32(0).u32(0).u64(16).u64(64).u64(64).bytes(&[51u8, 102, 204, 255].repeat(16));
    s.handle(TEX_REPLACE, &w.0, None);
    let o = mk(&mut s, 307, 64, &|_| -1.0)?;
    sample(&mut s, None, 610, 307, 501)?;
    let bad = wrong(o, 4, [0.8, 1.0, 0.2, 1.0]);
    println!("descriptor swizzle [blue, one, red, alpha]: texel {:?}, {bad} wrong", &o[..4]);
    if bad != 0 {
        return Err("a texture descriptor's swizzle is not read through".into());
    }

    // An app's drawable is a render target only; a texture made later over the same surface shares its VRAM
    // texture and is sampled, so it reads what the first one drew.
    const W: u64 = 1206;
    const H: u64 = 900; // >= VRAM_MIN_PIXELS
    const BPR: u64 = 4864;
    // SAFETY: plain syscalls; the surface's pages are only mtlvk's here.
    let fd = unsafe { libc::memfd_create(c"surface".as_ptr(), 0) };
    unsafe { libc::ftruncate(fd, (BPR * H) as i64) };
    let mut w = Wr::default();
    w.u64(700).u64(BPR * H).u64(0).u64(0).u32(1).u32(1);
    if s.handle(BUF_NEW, &w.0, Some(unsafe { OwnedFd::from_raw_fd(fd) })).unwrap()[0..4] != [0, 0, 0, 0] {
        return Err("surface BUF_NEW failed".into());
    }
    // BGRA8Unorm over the surface (iosurface = 1): RenderTarget, then RenderTarget | ShaderRead
    for (id, usage) in [(701u64, 0x4u64), (702, 0x4 | 0x1)] {
        let mut w = Wr::default();
        w.u64(id).u64(700).u32(2).u32(80).u64(W).u64(H).u64(1).u32(1).u32(1).u64(1).u64(0).u64(usage).u32(0x05040302).u32(1);
        w.u64(0).u64(BPR).u32(1).u32(0);
        if s.handle(TEX_NEW_BUF, &w.0, None).unwrap()[0] != 0 {
            return Err(format!("surface TEX_NEW_BUF {id} failed"));
        }
    }
    if !s.proxy_keys.contains_key(&701) || s.proxy_keys.get(&701) != s.proxy_keys.get(&702) {
        return Err("expected the two textures over one surface to share a VRAM texture".into());
    }
    // clear the first to (1, 0, 0, 1), then sample the second
    let mut pass = Wr::default();
    for i in 0..MAX_COLOR {
        pass.u64(if i == 0 { 701 } else { 0 }).u32(0).u32(0).u32(0).u32(2).u32(1).u32(0);
        pass.f64(1.0).f64(0.0).f64(0.0).f64(1.0).u64(0).u32(0).u32(0);
    }
    for _ in 0..2 {
        pass.u64(0).u32(0).u32(0).u32(0).u32(0).u32(0).u32(0).f64(0.0).f64(0.0).f64(0.0).f64(0.0).u64(0).u32(0).u32(0);
    }
    pass.u64(W).u64(H).u64(0).u64(1);
    let o = mk(&mut s, 308, 4 * W as usize * 4, &|_| -1.0)?;
    sample(&mut s, Some(&pass), 702, 308, 502)?;
    let bad = wrong(o, W as usize, [1.0, 0.0, 0.0, 1.0]);
    println!("sampled texture over a render-target-only drawable's surface: texel {:?}, {bad} wrong", &o[..4]);
    if bad != 0 {
        return Err("a texture sharing a render-target-only VRAM texture reads nothing".into());
    }
    selftest_reach(device, metallib)
}

/// x86Sim (PR #330): with every buffer mirrored (`no_import`, MTLVK_NO_IMPORT), a buffer the GPU reaches only
/// through an address must still be copied around the command buffer: via_ptr reads `src` and writes `dst` through
/// the addresses in its buffer(0). The CPU rewrites `src` after BUF_NEW (the GPU must see the new values) and the
/// GPU's writes to `dst` must reach the CPU. One command buffer per way of reaching them; a control case where
/// nothing reports them must see the stale copy (else the mirror path is not what is being tested).
fn selftest_reach(device: &Device, metallib: &[u8]) -> Res<()> {
    #[derive(Clone, Copy, PartialEq)]
    enum How {
        /// the argument buffer bound, `src`/`dst` in a C_TOUCH: what metalhostd sends for an argument buffer's slots
        /// and for a used heap's resources
        Touch,
        /// as Touch, `dst` reported as a texture over it (an argument buffer's texture slot)
        TouchTex,
        /// the argument buffer bound, `src`/`dst` declared with useResource (CS_USE)
        Use,
        /// the addresses in setBytes, nothing declared
        Bytes,
        /// the argument buffer bound, nothing reported
        Nothing,
    }
    const N: usize = 256;
    let cases: [(&str, u32, How, bool); 6] = [
        ("argument buffer, slots reported (C_TOUCH)", 2, How::Touch, true),
        ("a texture over dst reported (C_TOUCH), its buffer copied", 2, How::TouchTex, true),
        ("useResource (CS_USE)", 2, How::Use, true),
        ("addresses in setBytes, no useResource", 2, How::Bytes, true),
        ("older client (HELLO version 1), nothing reported", 1, How::Nothing, true),
        ("control: version 2, nothing reported (stale expected)", 2, How::Nothing, false),
    ];
    let mut failed = Vec::new();
    for (ci, &(name, version, how, fresh)) in cases.iter().enumerate() {
        // MTLVK_MIRROR_ALL=1 copies every mirror: the control sees fresh data too
        let fresh = fresh || *MIRROR_ALL;
        let (tx, rx) = std::sync::mpsc::channel::<(u32, Vec<u8>)>();
        let tx = Mutex::new(tx);
        let mut s = State::new(
            device.clone(),
            Arc::new(move |op, _, p| {
                let _ = tx.lock().unwrap().send((op, p));
            }),
        )?;
        s.no_import = true;
        let mut w = Wr::default();
        w.u32(version).u32(std::process::id());
        let hello = s.handle(HELLO, &w.0, None).unwrap();
        let mut r = Rd::new(&hello);
        r.bytes(28);
        let nl = r.u32();
        r.bytes(nl as usize);
        if r.u32() & FEATURE_TOUCH == 0 {
            return Err("HELLO does not offer FEATURE_TOUCH".into());
        }
        let mut w = Wr::default();
        w.u64(100).u64(metallib.len() as u64).bytes(metallib);
        if s.handle(LIB_NEW, &w.0, None).unwrap()[0..4] != [0; 4] {
            return Err("LIB_NEW failed".into());
        }
        let mut w = Wr::default();
        w.u64(230).u64(100).u32(7).u32(0).bytes(b"via_ptr");
        if s.handle(FUNC_NEW, &w.0, None).unwrap()[0..4] != [0; 4] {
            return Err("FUNC_NEW via_ptr".into());
        }
        let mut w = Wr::default();
        w.u64(231).u64(230).u32(0).u32(0);
        if s.handle(CPS_NEW, &w.0, None).unwrap()[0..4] != [0; 4] {
            return Err("CPS_NEW via_ptr".into());
        }
        let mk = |s: &mut State, id: u64, len: usize| -> Res<&'static mut [u8]> {
            // SAFETY: plain syscalls; the mapping is leaked for the test.
            let fd = unsafe { libc::memfd_create(c"selftest".as_ptr(), 0) };
            unsafe { libc::ftruncate(fd, len as i64) };
            let p = unsafe { libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, fd, 0) } as *mut u8;
            let mut w = Wr::default();
            w.u64(id).u64(len as u64).u64(0).u64(0).u32(1).u32(1);
            if s.handle(BUF_NEW, &w.0, Some(unsafe { OwnedFd::from_raw_fd(fd) })).unwrap()[0..4] != [0; 4] {
                return Err("BUF_NEW".into());
            }
            Ok(unsafe { std::slice::from_raw_parts_mut(p, len) })
        };
        let f32s = |b: &'static mut [u8]| unsafe { std::slice::from_raw_parts_mut(b.as_mut_ptr() as *mut f32, b.len() / 4) };
        let (src, dst, args) = (301u64, 302u64, 303u64);
        let sv = f32s(mk(&mut s, src, N * 4)?);
        let dv = f32s(mk(&mut s, dst, N * 4)?);
        let av = mk(&mut s, args, 24)?;
        if how == How::TouchTex {
            // R32Float, 256x1, shader-read, over dst
            let mut w = Wr::default();
            w.u64(304).u64(dst).u32(2).u32(55).u64(N as u64).u64(1).u64(1).u32(1).u32(1).u64(1).u64(0).u64(1).u32(0x05040302).u32(1);
            w.u64(0).u64((N * 4) as u64).u32(0).u32(0);
            if s.handle(TEX_NEW_BUF, &w.0, None).unwrap()[0..4] != [0; 4] {
                return Err("TEX_NEW_BUF over dst".into());
            }
        }
        if ![src, dst, args].iter().all(|id| s.mirrors.contains_key(id)) {
            return Err("MTLVK_NO_IMPORT: a buffer was not mirrored".into());
        }
        let gpu_of = |s: &State, id: u64| s.buf(id).unwrap().gpu_address();
        let mut ptrs = Wr::default();
        ptrs.u64(gpu_of(&s, src)).u64(gpu_of(&s, dst)).u32(N as u32).u32(0);
        // CPU writes after BUF_NEW (which copied the then-zero pages to the GPU): only a copy at the commit shows them
        for (i, x) in sv.iter_mut().enumerate() {
            *x = 3.0 * i as f32 + 7.0;
        }
        dv.fill(-1.0);
        av.copy_from_slice(&ptrs.0);
        let mut w = Wr::default();
        w.u64(400);
        s.handle(QUEUE_NEW, &w.0, None);
        let mut cmds = Wr::default();
        let mut n = 0u32;
        let mut cmd = |k: u32, body: &Wr| {
            cmds.u32(k).u32(body.0.len() as u32).bytes(&body.0);
            n += 1;
        };
        let mut x = Wr::default();
        x.u32(0).u32(0);
        cmd(C_CS_BEGIN, &x);
        let mut x = Wr::default();
        x.u64(231);
        cmd(C_CS_PIPELINE, &x);
        let mut x = Wr::default();
        if how == How::Bytes {
            x.u32(0).u32(ptrs.0.len() as u32).bytes(&ptrs.0);
            cmd(C_CS_BYTES, &x);
        } else {
            x.u64(args).u64(0).u32(0).u32(0);
            cmd(C_CS_BUFFER, &x);
        }
        if how == How::Use {
            for (id, usage) in [(src, 1u32), (dst, 2)] {
                let mut x = Wr::default();
                x.u64(id).u32(usage).u32(0);
                cmd(C_CS_USE, &x);
            }
        }
        let mut x = Wr::default();
        x.u32(0).u32(0).u64(N as u64).u64(1).u64(1).u64(64).u64(1).u64(1);
        cmd(C_CS_DISPATCH, &x);
        cmd(C_CS_END, &Wr::default());
        if how == How::Touch || how == How::TouchTex {
            // as metalhostd appends it: after the encoders, with an id already deleted (ignored)
            let mut x = Wr::default();
            x.u32(3).u32(0).u64(src).u64(if how == How::Touch { dst } else { 304 }).u64(0xdead);
            cmd(C_TOUCH, &x);
        }
        let mut w = Wr::default();
        w.u64(400).u64(500 + ci as u64).u32(n).u32(0).bytes(&cmds.0);
        s.handle(CB_COMMIT, &w.0, None);
        let (_, p) = rx.recv_timeout(std::time::Duration::from_secs(20)).map_err(err("completion"))?;
        let mut r = Rd::new(&p);
        let (_, status) = (r.u64(), r.u32());
        let wrong = (0..N).filter(|&i| dv[i] != sv[i] * 2.0 + 1.0).count();
        let ok = status == 4 && (wrong == 0) == fresh;
        println!("reach: {name}: status {status}, {wrong}/{N} wrong (dst[1] = {}, {} expected): {}", dv[1], if fresh { "0" } else { "all" }, if ok { "ok" } else { "FAIL" });
        if !ok {
            failed.push(name);
        }
    }
    if failed.is_empty() {
        Ok(())
    } else {
        Err(format!("buffers reached through an address, mirrored: {}", failed.join("; ")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Both forms of the copy back store the words the GPU changed, and none that only the guest's CPU did.
    #[test]
    fn copy_back_leaves_the_cpus_words() {
        let mut x = 88172645463325252u64;
        let mut rnd = |n: usize| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x % n.max(1) as u64) as usize
        };
        for _ in 0..5000 {
            let (len, off) = (rnd(400), rnd(9));
            let was: Vec<u8> = (0..off + len).map(|_| rnd(256) as u8).collect();
            let (mut gpu, mut host) = (was.clone(), was.clone());
            for _ in 0..rnd(12).min(len) {
                gpu[off + rnd(len)] = rnd(256) as u8;
                host[off + rnd(len)] = rnd(256) as u8;
            }
            let mut want = host.clone();
            for w in (0..len).step_by(4) {
                let w = off + w..off + (w + 4).min(len);
                if w.len() == 4 && gpu[w.clone()] != was[w.clone()] {
                    want[w.clone()].copy_from_slice(&gpu[w]);
                } else if w.len() < 4 {
                    w.filter(|&i| gpu[i] != was[i]).for_each(|i| want[i] = gpu[i]);
                }
            }
            for f in [to_host_range, to_host_words] {
                let (mut h, mut s) = (host.clone(), was.clone());
                f(&gpu[off..], &mut s[off..], h.as_mut_ptr() as usize + off);
                assert!(h == want && s[off..] == gpu[off..]);
            }
        }
    }

    /// VKMTL_CPS_NEW's stage input block as metalhostd writes it (vk_put_stage_input): the check
    /// p27-pipeline-layout-descriptors' two floats per thread in x, plus a dynamic-stride layout and an indexed step.
    #[test]
    fn stage_input_block_decodes_as_metalhostd_writes_it() {
        let mut w = Wr::default();
        // has, MTLIndexTypeUInt32, index buffer 4, 2 layouts, 3 attributes, pad
        w.u32(1).u32(1).u32(4).u32(2).u32(3).u32(0);
        w.u32(0).u32(8).u32(5).u32(1); // buffer 0: stride 8, threadPositionInGridX, rate 1
        w.u32(3).u32(u32::MAX).u32(7).u32(2); // buffer 3: MTLBufferLayoutStrideDynamic, x indexed, rate 2
        w.u32(0).u32(28).u32(0).u32(0); // float at 0 of buffer 0
        w.u32(1).u32(28).u32(4).u32(0); // float at 4 of buffer 0
        w.u32(5).u32(9).u32(0).u32(3); // uchar4 normalized at 0 of buffer 3
        let d = stage_input_desc(&mut Rd::new(&w.0)).unwrap().expect("a stage input descriptor");
        assert_eq!(d.index_type, IndexType::UInt32);
        assert_eq!(d.index_buffer_index, 4);
        let l0 = d.layouts[&0];
        assert_eq!((l0.stride, l0.step_function, l0.step_rate), (Some(8), StepFunction::ThreadPositionInGridX, 1));
        let l3 = d.layouts[&3];
        assert_eq!((l3.stride, l3.step_function, l3.step_rate), (None, StepFunction::ThreadPositionInGridXIndexed, 2));
        assert_eq!(d.attributes[&1], StageInputAttributeDescriptor::new(AttributeFormat::Float, 4, 0));
        assert_eq!(d.attributes[&5], StageInputAttributeDescriptor::new(AttributeFormat::UChar4Normalized, 0, 3));
    }

    /// A descriptor without attributes travels as has = 0: the pipeline is built without one, as before.
    #[test]
    fn stage_input_block_without_attributes_is_none() {
        let mut w = Wr::default();
        w.u32(0).u32(0).u32(0).u32(0).u32(0).u32(0);
        assert!(stage_input_desc(&mut Rd::new(&w.0)).unwrap().is_none());
    }

    /// x86Sim (issue #295): a client that reads nothing never holds the sender (the runtime's completion thread, which
    /// every connection's completed handlers share), and what it reads later comes in the order sent.
    #[test]
    fn outbox_never_blocks_and_keeps_order() {
        let (a, mut b) = UnixStream::pair().unwrap();
        let ob = Arc::new(Outbox { fd: a.as_raw_fd(), q: Mutex::new(OutboxQ::default()), more: std::sync::Condvar::new() });
        let (w, o) = (a.try_clone().unwrap(), ob.clone());
        let writer = std::thread::spawn(move || o.write_queued(w, 0));
        const N: u32 = 2000;
        const LEN: usize = 4096;
        let t0 = std::time::Instant::now();
        // 8 MB: far past a Unix socket's buffer, unread while sent
        for i in 0..N {
            let mut m = vec![(i % 251) as u8; LEN];
            m[..4].copy_from_slice(&i.to_le_bytes());
            ob.send(0, m);
        }
        assert!(t0.elapsed() < std::time::Duration::from_secs(2), "send blocked on a client that reads nothing");
        let mut m = vec![0u8; LEN];
        for i in 0..N {
            b.read_exact(&mut m).unwrap();
            assert_eq!(u32::from_le_bytes(m[..4].try_into().unwrap()), i);
            assert!(m[4..].iter().all(|&x| x == (i % 251) as u8));
        }
        ob.close();
        writer.join().unwrap();
        // after the close nothing is sent, and nothing blocks
        ob.send(0, vec![1; 16]);
    }

    #[test]
    fn stage_input_block_truncated_or_bad_is_refused() {
        let mut w = Wr::default();
        w.u32(1).u32(0).u32(0).u32(1).u32(0).u32(0).u32(0).u32(8);
        assert!(stage_input_desc(&mut Rd::new(&w.0)).is_err());
        let mut w = Wr::default();
        w.u32(1).u32(0).u32(0).u32(0).u32(1).u32(0).u32(0).u32(999).u32(0).u32(0);
        assert!(stage_input_desc(&mut Rd::new(&w.0)).is_err());
    }

    /// A surface is refreshed when its bytes' hash changes: the hash must move on any change, in either path (one
    /// thread below 4 MB, four above), and stay put otherwise.
    #[test]
    fn bytes_hash_moves_on_any_change() {
        for len in [0usize, 1, 7, 8, 9, 4095, 1 << 16, (4 << 20) + 13] {
            let mut a: Vec<u8> = (0..len).map(|i| (i * 7 % 251) as u8).collect();
            let h = bytes_hash(&a);
            assert_eq!(h, bytes_hash(&a), "len {len}: not deterministic");
            for at in [0, len / 3, len / 2, len.saturating_sub(1)] {
                if len == 0 {
                    break;
                }
                a[at] ^= 1;
                assert_ne!(h, bytes_hash(&a), "len {len}: a change at {at} went unseen");
                a[at] ^= 1;
            }
            let mut longer = a.clone();
            longer.push(0);
            assert_ne!(h, bytes_hash(&longer), "len {len}: a trailing byte went unseen");
        }
    }

    /// One row rewritten in a screen-sized plane, as a layer redraw does, is seen by the hash.
    #[test]
    fn bytes_hash_sees_one_changed_row_of_a_screen() {
        let (bpr, rows) = (1320usize * 4, 2868usize);
        let mut plane = vec![0x80u8; bpr * rows];
        let h = bytes_hash(&plane);
        plane[bpr * 1000..bpr * 1001].fill(0x81);
        assert_ne!(h, bytes_hash(&plane));
    }
}
