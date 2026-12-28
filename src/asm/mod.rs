//! assembly core: `global_asm!` calls and declarations.

use crate::abi::*;
use crate::proto::{WL_CALLBACK, ev};
use crate::vk::{Draw, FrameCtx, Push, Upload, VkFns};
use ash::vk;
use std::arch::global_asm;
use std::ffi::c_char;
use std::mem::offset_of;

// one call: macros and local symbols are visible in all files.
global_asm!(
    include_str!("macros.s"),
    include_str!("geom.s"),
    include_str!("object.s"),
    include_str!("wire.s"),
    include_str!("io.s"),
    include_str!("loop.s"),
    include_str!("surface.s"),
    include_str!("record.s"),
    include_str!("layout.s"),
    include_str!("anim.s"),
    include_str!("popup.s"),
    include_str!("layer.s"),
    include_str!("kms.s"),
    KMS_MAX = const KMS_MAX,
    KP_OBJECT = const offset_of!(KmsProp, object),
    KP_PROP = const offset_of!(KmsProp, prop),
    KP_VALUE = const offset_of!(KmsProp, value),
    KP_SIZE = const size_of::<KmsProp>(),
    KR_FD = const offset_of!(KmsRequest, fd),
    KR_FLAGS = const offset_of!(KmsRequest, flags),
    KR_USER = const offset_of!(KmsRequest, user),
    KR_PROPS = const offset_of!(KmsRequest, props),
    KR_N = const offset_of!(KmsRequest, n),
    FE_USER = const offset_of!(FlipEvent, user),
    FE_TIME = const offset_of!(FlipEvent, time_ns),
    FE_SEQUENCE = const offset_of!(FlipEvent, sequence),
    FE_CRTC = const offset_of!(FlipEvent, crtc),
    FE_SIZE = const size_of::<FlipEvent>(),
    LR_SIZE = const offset_of!(LayerRules, size),
    LR_ANCHOR = const offset_of!(LayerRules, anchor),
    LR_ZONE = const offset_of!(LayerRules, zone),
    LR_MARGIN = const offset_of!(LayerRules, margin),
    PP_SIZE = const offset_of!(Positioner, size),
    PP_RECT = const offset_of!(Positioner, anchor_rect),
    PP_OFFSET = const offset_of!(Positioner, offset),
    PP_ANCHOR = const offset_of!(Positioner, anchor),
    PP_GRAVITY = const offset_of!(Positioner, gravity),
    PP_ADJUST = const offset_of!(Positioner, adjust),
    MAX_OBJECTS = const MAX_OBJECTS,
    BUF_SIZE = const BUF_SIZE,
    MAX_MSG = const MAX_MSG,
    MAX_FDS_OUT = const MAX_FDS_OUT,
    CORE_DEAD = const offset_of!(Core, dead),
    CORE_RENDER = const offset_of!(Core, hooks.render),
    CORE_REAP = const offset_of!(Core, hooks.reap),
    CORE_CLIENTS = const offset_of!(Core, clients),
    CORE_EPFD = const offset_of!(Core, epfd),
    CORE_QUIT = const offset_of!(Core, quit),
    CORE_DIRTY = const offset_of!(Core, dirty),
    CORE_AGAIN = const offset_of!(Core, again),
    SOURCE_HANDLER = const offset_of!(Source, handler),
    C_NEXT = const offset_of!(Client, next),
    C_FD = const offset_of!(Client, fd),
    C_IN_BUF = const offset_of!(Client, in_buf),
    C_IN_LEN = const offset_of!(Client, in_len),
    C_POLLOUT = const offset_of!(Client, pollout),
    MAX_FDS_IN = const MAX_FDS_IN,
    I_REQUESTS = const offset_of!(IfaceDesc, requests),
    I_N_REQUESTS = const offset_of!(IfaceDesc, n_requests),
    MSG_SIZE = const size_of::<MsgDesc>(),
    MSG_HANDLER = const offset_of!(MsgDesc, handler),
    MSG_SINCE = const offset_of!(MsgDesc, since),
    MSG_DESTRUCTOR = const offset_of!(MsgDesc, destructor),
    C_OBJECTS = const offset_of!(Client, objects),
    C_OUT_BUF = const offset_of!(Client, out_buf),
    C_CORE = const offset_of!(Client, core),
    C_STATE = const offset_of!(Client, state),
    C_OUT_LEN = const offset_of!(Client, out_len),
    C_FDS_IN_LEN = const offset_of!(Client, fds_in_len),
    C_FDS_OUT_LEN = const offset_of!(Client, fds_out_len),
    C_FDS_IN = const offset_of!(Client, fds_in),
    C_FDS_OUT = const offset_of!(Client, fds_out),
    C_MAX_ID = const offset_of!(Client, max_id),
    C_ERROR_CODE = const offset_of!(Client, error_code),
    O_IFACE = const offset_of!(Object, iface),
    O_DATA = const offset_of!(Object, data),
    O_VERSION = const offset_of!(Object, version),
    O_FLAGS = const offset_of!(Object, flags),
    MSG_SIG = const offset_of!(MsgDesc, sig),
    MSG_TYPES = const offset_of!(MsgDesc, types),
    EV_ERROR = const ev::wl_display::ERROR.0,
    EV_DELETE_ID = const ev::wl_display::DELETE_ID.0,
    B_REFS = const offset_of!(Buffer, refs),
    B_USES = const offset_of!(Buffer, uses),
    B_WIDTH = const offset_of!(Buffer, width),
    B_HEIGHT = const offset_of!(Buffer, height),
    B_FORMAT = const offset_of!(Buffer, format),
    B_ID = const offset_of!(Buffer, id),
    B_CLIENT = const offset_of!(Buffer, client),
    SP_BUFFER = const offset_of!(Surface, pending.buffer),
    SP_ATTACHED = const offset_of!(Surface, pending.attached),
    SP_SURFACE_DAMAGE = const offset_of!(Surface, pending.surface_damage),
    SP_DAMAGE = const offset_of!(Surface, pending.damage),
    SP_N_FRAMES = const offset_of!(Surface, pending.n_frames),
    SP_FRAMES = const offset_of!(Surface, pending.frames),
    SP_SCALE = const offset_of!(Surface, pending.scale),
    SP_TRANSFORM = const offset_of!(Surface, pending.transform),
    SC_BUFFER = const offset_of!(Surface, current.buffer),
    SC_DAMAGE = const offset_of!(Surface, current.damage),
    SS_BUFFER = const offset_of!(SurfaceState, buffer),
    SS_DAMAGE = const offset_of!(SurfaceState, damage),
    SS_SURFACE_DAMAGE = const offset_of!(SurfaceState, surface_damage),
    SS_SCALE = const offset_of!(SurfaceState, scale),
    SS_TRANSFORM = const offset_of!(SurfaceState, transform),
    SS_ATTACHED = const offset_of!(SurfaceState, attached),
    SS_N_FRAMES = const offset_of!(SurfaceState, n_frames),
    SS_FRAMES = const offset_of!(SurfaceState, frames),
    SS_VIEW_SRC = const offset_of!(SurfaceState, view_src),
    SS_VIEW_DST = const offset_of!(SurfaceState, view_dst),
    SS_INPUT = const offset_of!(SurfaceState, input),
    S_FRAMES = const offset_of!(Surface, frames),
    S_PENDING = const offset_of!(Surface, pending),
    S_CURRENT = const offset_of!(Surface, current),
    S_CACHED = const offset_of!(Surface, cached),
    S_SYNC = const offset_of!(Surface, sync),
    S_HAS_CACHED = const offset_of!(Surface, has_cached),
    S_LINKS = const offset_of!(Surface, links),
    tree_applied = sym crate::tree::applied,
    view_check = sym crate::viewport::check,
    region_assign = sym crate::region::assign,
    S_COMMIT_HOOK = const offset_of!(Surface, commit_hook),
    S_WIDTH = const offset_of!(Surface, width),
    S_HEIGHT = const offset_of!(Surface, height),
    S_FORMAT = const offset_of!(Surface, format),
    S_MAPPED = const offset_of!(Surface, mapped),
    S_CLIENT = const offset_of!(Surface, client),
    S_LAST_TIME = const offset_of!(Surface, last_time),
    MAX_FRAMES = const MAX_FRAMES,
    EV_CALLBACK_DONE = const ev::wl_callback::DONE.0,
    EV_BUFFER_RELEASE = const ev::wl_buffer::RELEASE.0,
    WL_CALLBACK = sym WL_CALLBACK,
    buffer_free = sym crate::shm::buffer_free,
    COL_VALUE = const offset_of!(Column, value),
    COL_MIN = const offset_of!(Column, min_w),
    COL_MAX = const offset_of!(Column, max_w),
    COL_KIND = const offset_of!(Column, kind),
    COL_MODE = const offset_of!(Column, mode),
    COL_SIZE = const size_of::<Column>(),
    WS_OFFSET = const offset_of!(Workspace, offset),
    WS_PREV = const offset_of!(Workspace, prev_offset),
    WS_RESTORE = const offset_of!(Workspace, restore_offset),
    WS_N = const offset_of!(Workspace, n),
    WS_ACTIVE = const offset_of!(Workspace, active),
    WS_HAS_PREV = const offset_of!(Workspace, has_prev),
    WS_HAS_RESTORE = const offset_of!(Workspace, has_restore),
    A_X = const offset_of!(Area, x),
    A_Y = const offset_of!(Area, y),
    A_W = const offset_of!(Area, w),
    A_H = const offset_of!(Area, h),
    A_GAPS = const offset_of!(Area, gaps),
    A_OUT_W = const offset_of!(Area, out_w),
    A_OUT_H = const offset_of!(Area, out_h),
    SPRING_FROM = const offset_of!(Spring, from),
    SPRING_TO = const offset_of!(Spring, to),
    SPRING_VELOCITY = const offset_of!(Spring, velocity),
    SPRING_OMEGA = const offset_of!(Spring, omega),
    SPRING_START = const offset_of!(Spring, start),
    SPRING_SIZE = const size_of::<Spring>(),
    MAX_COLUMNS = const MAX_COLUMNS,
    WIDTH_FIXED = const WIDTH_FIXED,
    MODE_MAXIMIZED = const MODE_MAXIMIZED,
    MODE_FULLSCREEN = const MODE_FULLSCREEN,
    FC_FNS = const offset_of!(FrameCtx, fns),
    FC_CMD = const offset_of!(FrameCtx, cmd),
    FC_IMAGE = const offset_of!(FrameCtx, image),
    FC_VIEW = const offset_of!(FrameCtx, view),
    FC_WIDTH = const offset_of!(FrameCtx, width),
    FC_FINAL_LAYOUT = const offset_of!(FrameCtx, final_layout),
    FC_CLEAR = const offset_of!(FrameCtx, clear),
    FC_SCISSOR = const offset_of!(FrameCtx, scissor),
    FC_LOAD = const offset_of!(FrameCtx, load),
    FC_PIPES = const offset_of!(FrameCtx, pipes),
    FC_LAYOUTS = const offset_of!(FrameCtx, layouts),
    FC_FOREIGN = const offset_of!(FrameCtx, foreign),
    FC_N_FOREIGN = const offset_of!(FrameCtx, n_foreign),
    FC_QUEUE_FAMILY = const offset_of!(FrameCtx, queue_family),
    FC_FOREIGN_FAMILY = const offset_of!(FrameCtx, foreign_family),
    FC_UPLOADS = const offset_of!(FrameCtx, uploads),
    FC_DRAWS = const offset_of!(FrameCtx, draws),
    FC_N_UPLOADS = const offset_of!(FrameCtx, n_uploads),
    FC_N_DRAWS = const offset_of!(FrameCtx, n_draws),
    VF_BEGIN = const offset_of!(VkFns, begin),
    VF_END = const offset_of!(VkFns, end),
    VF_BARRIER = const offset_of!(VkFns, barrier),
    VF_COPY = const offset_of!(VkFns, copy),
    VF_BEGIN_RENDERING = const offset_of!(VkFns, begin_rendering),
    VF_END_RENDERING = const offset_of!(VkFns, end_rendering),
    VF_SET_VIEWPORT = const offset_of!(VkFns, set_viewport),
    VF_SET_SCISSOR = const offset_of!(VkFns, set_scissor),
    VF_BIND_PIPELINE = const offset_of!(VkFns, bind_pipeline),
    VF_PUSH_DESCRIPTOR = const offset_of!(VkFns, push_descriptor),
    VF_PUSH_CONSTANTS = const offset_of!(VkFns, push_constants),
    VF_DRAW = const offset_of!(VkFns, draw),
    UP_STAGING = const offset_of!(Upload, staging),
    UP_IMAGE = const offset_of!(Upload, image),
    UP_REGION = const offset_of!(Upload, region),
    UP_FIRST_USE = const offset_of!(Upload, first_use),
    UP_SIZE = const size_of::<Upload>(),
    DR_VIEW = const offset_of!(Draw, view),
    DR_PIPE = const offset_of!(Draw, pipe),
    DR_PUSH = const offset_of!(Draw, push),
    DR_SIZE = const size_of::<Draw>(),
    PUSH_SIZE = const size_of::<Push>(),
    IB_OLD = const offset_of!(vk::ImageMemoryBarrier2, old_layout),
    IB_NEW = const offset_of!(vk::ImageMemoryBarrier2, new_layout),
    IB_IMAGE = const offset_of!(vk::ImageMemoryBarrier2, image),
    IB_SRC_STAGE = const offset_of!(vk::ImageMemoryBarrier2, src_stage_mask),
    IB_SRC_ACCESS = const offset_of!(vk::ImageMemoryBarrier2, src_access_mask),
    IB_DST_STAGE = const offset_of!(vk::ImageMemoryBarrier2, dst_stage_mask),
    IB_DST_ACCESS = const offset_of!(vk::ImageMemoryBarrier2, dst_access_mask),
    IB_SRC_QF = const offset_of!(vk::ImageMemoryBarrier2, src_queue_family_index),
    IB_DST_QF = const offset_of!(vk::ImageMemoryBarrier2, dst_queue_family_index),
    IB_RANGE = const offset_of!(vk::ImageMemoryBarrier2, subresource_range),
    SR_ASPECT = const offset_of!(vk::ImageSubresourceRange, aspect_mask),
    SR_LEVELS = const offset_of!(vk::ImageSubresourceRange, level_count),
    SR_LAYERS = const offset_of!(vk::ImageSubresourceRange, layer_count),
    DI_IMAGE_COUNT = const offset_of!(vk::DependencyInfo, image_memory_barrier_count),
    DI_IMAGES = const offset_of!(vk::DependencyInfo, p_image_memory_barriers),
    BI_FLAGS = const offset_of!(vk::CommandBufferBeginInfo, flags),
    CB_BUFFER = const offset_of!(vk::CopyBufferToImageInfo2, src_buffer),
    CB_IMAGE = const offset_of!(vk::CopyBufferToImageInfo2, dst_image),
    CB_LAYOUT = const offset_of!(vk::CopyBufferToImageInfo2, dst_image_layout),
    CB_COUNT = const offset_of!(vk::CopyBufferToImageInfo2, region_count),
    CB_REGIONS = const offset_of!(vk::CopyBufferToImageInfo2, p_regions),
    RA_VIEW = const offset_of!(vk::RenderingAttachmentInfo, image_view),
    RA_LAYOUT = const offset_of!(vk::RenderingAttachmentInfo, image_layout),
    RA_LOAD = const offset_of!(vk::RenderingAttachmentInfo, load_op),
    RA_STORE = const offset_of!(vk::RenderingAttachmentInfo, store_op),
    RA_CLEAR = const offset_of!(vk::RenderingAttachmentInfo, clear_value),
    RI_AREA = const offset_of!(vk::RenderingInfo, render_area),
    RI_LAYERS = const offset_of!(vk::RenderingInfo, layer_count),
    RI_COLOR_COUNT = const offset_of!(vk::RenderingInfo, color_attachment_count),
    RI_COLORS = const offset_of!(vk::RenderingInfo, p_color_attachments),
    WD_COUNT = const offset_of!(vk::WriteDescriptorSet, descriptor_count),
    WD_TYPE = const offset_of!(vk::WriteDescriptorSet, descriptor_type),
    WD_IMAGES = const offset_of!(vk::WriteDescriptorSet, p_image_info),
    II_VIEW = const offset_of!(vk::DescriptorImageInfo, image_view),
    II_LAYOUT = const offset_of!(vk::DescriptorImageInfo, image_layout),
    ST_IMAGE_BARRIER = const vk::StructureType::IMAGE_MEMORY_BARRIER_2.as_raw(),
    ST_DEPENDENCY = const vk::StructureType::DEPENDENCY_INFO.as_raw(),
    ST_BEGIN = const vk::StructureType::COMMAND_BUFFER_BEGIN_INFO.as_raw(),
    ST_COPY = const vk::StructureType::COPY_BUFFER_TO_IMAGE_INFO_2.as_raw(),
    ST_ATTACHMENT = const vk::StructureType::RENDERING_ATTACHMENT_INFO.as_raw(),
    ST_RENDERING = const vk::StructureType::RENDERING_INFO.as_raw(),
    ST_WRITE = const vk::StructureType::WRITE_DESCRIPTOR_SET.as_raw(),
    LAYOUT_COLOR = const vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL.as_raw(),
    LAYOUT_SHADER_READ = const vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL.as_raw(),
    LAYOUT_GENERAL = const vk::ImageLayout::GENERAL.as_raw(),
    LAYOUT_TRANSFER_DST = const vk::ImageLayout::TRANSFER_DST_OPTIMAL.as_raw(),
    LAYOUT_TRANSFER_SRC = const vk::ImageLayout::TRANSFER_SRC_OPTIMAL.as_raw(),
    LOAD_LOAD = const vk::AttachmentLoadOp::LOAD.as_raw(),
    LOAD_CLEAR = const vk::AttachmentLoadOp::CLEAR.as_raw(),
    STORE_STORE = const vk::AttachmentStoreOp::STORE.as_raw(),
    DESC_COMBINED = const vk::DescriptorType::COMBINED_IMAGE_SAMPLER.as_raw(),
    ASPECT_COLOR = const vk::ImageAspectFlags::COLOR.as_raw(),
    ONE_TIME_SUBMIT = const vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT.as_raw(),
    STAGE_FRAGMENT = const vk::PipelineStageFlags2::FRAGMENT_SHADER.as_raw(),
    STAGE_COPY = const vk::PipelineStageFlags2::COPY.as_raw(),
    STAGE_COLOR_OUTPUT = const vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT.as_raw(),
    ACCESS_TRANSFER_WRITE = const vk::AccessFlags2::TRANSFER_WRITE.as_raw(),
    ACCESS_TRANSFER_READ = const vk::AccessFlags2::TRANSFER_READ.as_raw(),
    ACCESS_SAMPLED_READ = const vk::AccessFlags2::SHADER_SAMPLED_READ.as_raw(),
    ACCESS_COLOR_WRITE = const vk::AccessFlags2::COLOR_ATTACHMENT_WRITE.as_raw(),
    ACCESS_COLOR = const vk::AccessFlags2::COLOR_ATTACHMENT_WRITE.as_raw()
        | vk::AccessFlags2::COLOR_ATTACHMENT_READ.as_raw(),
    PUSH_STAGES = const vk::ShaderStageFlags::VERTEX.as_raw()
        | vk::ShaderStageFlags::FRAGMENT.as_raw(),
);

// `layout.s` copies columns 32 + 8 bytes at a time and assumes the array starts at the front.
const _: () = assert!(size_of::<Column>() == 40 && offset_of!(Workspace, columns) == 0);

// the slots of the workspace (R_*) in `record.s` must fit these structures.
const _: () = {
    assert!(size_of::<vk::ImageMemoryBarrier2>() <= 96);
    assert!(size_of::<vk::DependencyInfo>() <= 64);
    assert!(size_of::<vk::RenderingAttachmentInfo>() <= 72);
    assert!(size_of::<vk::RenderingInfo>() <= 72);
    assert!(size_of::<vk::CopyBufferToImageInfo2>() <= 48);
    assert!(size_of::<vk::WriteDescriptorSet>() <= 64);
    assert!(size_of::<vk::DescriptorImageInfo>() <= 24);
    assert!(size_of::<vk::CommandBufferBeginInfo>() <= 32);
    assert!(offset_of!(FrameCtx, height) == offset_of!(FrameCtx, width) + 4);
};

unsafe extern "C" {
    /// an empty side is ignored; if both are empty the result is `{0,0,0,0}`.
    pub fn zp_rect_union(out: *mut Rect, a: *const Rect, b: *const Rect);
    /// no intersection returns 0 and writes `{0,0,0,0}`.
    pub fn zp_rect_intersect(out: *mut Rect, a: *const Rect, b: *const Rect) -> u32;
    /// copies row by row; never touches outside `row_bytes`.
    pub fn zp_copy_rows(
        dst: *mut u8,
        src: *const u8,
        dst_stride: usize,
        src_stride: usize,
        row_bytes: usize,
        rows: usize,
    );

    /// fills the slot. null if the id is 0, the slot is full, the id is above `max_id + 1`, or it's out of the table.
    pub fn zp_object_add(
        c: *mut Client,
        id: u32,
        iface: *const IfaceDesc,
        version: u32,
        data: u64,
    ) -> *mut Object;
    /// null if the slot is empty.
    pub fn zp_object_get(c: *mut Client, id: u32) -> *mut Object;
    /// empties the slot and sends `wl_display.delete_id`.
    pub fn zp_object_remove(c: *mut Client, id: u32);

    /// decodes the message body. 0: ok; 1: invalid object; 2: bad message.
    /// for an object argument, `v` is the id and `len` is the object's `data` field.
    /// fds are taken from `fds_in` only if the whole message is valid.
    pub fn zp_wire_decode(
        c: *mut Client,
        body: *const u8,
        len: u32,
        desc: *const MsgDesc,
        out: *mut Arg,
    ) -> i32;
    /// writes the event into `out_buf`; kills the client if there's no room. takes ownership of the sent fd.
    pub fn zp_event(
        c: *mut Client,
        id: u32,
        opcode: u32,
        sig: *const c_char,
        args: *const Arg,
    ) -> i32;
    /// writes `wl_display.error`, marks the client dead, always returns -1.
    pub fn zp_post_error(c: *mut Client, id: u32, code: u32, msg: *const c_char) -> i32;

    /// the client's `Source` handler: reads, dispatches, sends pending output.
    pub fn zp_client_handler(source: *mut Source, events: u32);
    /// one `recvmsg`. -1 if the connection ended or there's an error.
    pub fn zp_client_read(c: *mut Client) -> i32;
    /// hands every complete message in `in_buf` to its handler.
    pub fn zp_client_dispatch(c: *mut Client);
    /// sends `out_buf`; if the socket is full it waits for `EPOLLOUT`. -1 if disconnected.
    pub fn zp_client_flush(c: *mut Client) -> i32;
    /// one turn: dispatch events, draw if needed, send output, collect the dead.
    /// returns the event count or a negative errno.
    pub fn zp_core_turn(core: *mut Core, timeout_ms: i32) -> i32;
    /// returns when `quit` happens. 0 or a negative errno.
    pub fn zp_core_run(core: *mut Core) -> i32;

    /// requests that were accepted and ignored.
    pub fn zp_noop(c: *mut Client, id: u32, args: *const Arg) -> i32;
    pub fn zp_surface_attach(c: *mut Client, id: u32, args: *const Arg) -> i32;
    pub fn zp_surface_damage(c: *mut Client, id: u32, args: *const Arg) -> i32;
    pub fn zp_surface_damage_buffer(c: *mut Client, id: u32, args: *const Arg) -> i32;
    pub fn zp_surface_frame(c: *mut Client, id: u32, args: *const Arg) -> i32;
    pub fn zp_surface_commit(c: *mut Client, id: u32, args: *const Arg) -> i32;
    pub fn zp_surface_set_buffer_scale(c: *mut Client, id: u32, args: *const Arg) -> i32;
    pub fn zp_surface_set_buffer_transform(c: *mut Client, id: u32, args: *const Arg) -> i32;
    pub fn zp_buffer_destroy(c: *mut Client, id: u32, args: *const Arg) -> i32;
    /// fires the surface's pending frame callbacks.
    pub fn zp_surface_frame_done(s: *mut Surface, time_ms: u32);
    /// puts the state gathered in `src` on top of `dst`; the one-time parts of `src` are emptied.
    /// the replaced buffer is released.
    pub fn zp_state_merge(s: *mut Surface, dst: *mut SurfaceState, src: *mut SurfaceState);
    /// makes `src` the surface's current state.
    pub fn zp_surface_apply(s: *mut Surface, src: *mut SurfaceState);
    /// the logical size of the surface. 0 or a `wp_viewport` error code (`out` is not written).
    pub fn zp_view_size(st: *const SurfaceState, buf_w: i32, buf_h: i32, out: *mut [i32; 2])
    -> i32;
    /// drops one ownership; frees it if it was the last.
    pub fn zp_buffer_unref(b: *mut Buffer);
    /// ends a use that started with a commit and drops its ownership; if it was the last use
    /// `wl_buffer.release` yollar.
    pub fn zp_buffer_release(b: *mut Buffer);

    /// position and speed of `n` springs at the time `now`.
    pub fn zp_springs_eval(s: *const Spring, n: usize, now: f64, pos: *mut f64, vel: *mut f64);
    /// clamps `p` to 0..1.
    pub fn zp_ease_out_expo(p: f64) -> f64;
    pub fn zp_ease_out_quad(p: f64) -> f64;

    pub fn zp_ws_insert(ws: *mut Workspace, a: *const Area, c: *const Column) -> i32;
    pub fn zp_ws_remove(ws: *mut Workspace, a: *const Area, index: u32);
    pub fn zp_ws_focus(ws: *mut Workspace, a: *const Area, index: u32);
    pub fn zp_ws_move(ws: *mut Workspace, a: *const Area, to: u32);
    pub fn zp_ws_set_mode(ws: *mut Workspace, a: *const Area, index: u32, mode: u32);
    pub fn zp_ws_refit(ws: *mut Workspace, a: *const Area);
    pub fn zp_ws_scroll_needed(ws: *const Workspace, a: *const Area, index: u32) -> f64;
    /// `out` must hold at least `ws.n` items.
    pub fn zp_ws_rects(ws: *const Workspace, a: *const Area, out: *mut [f64; 4]);

    /// the popup's place and size (x, y, w, h), relative to the parent's geometry. `bounds` is the screen
    /// at the same coordinates. `anchor` and `gravity` must be at most 8.
    pub fn zp_popup_place(p: *const Positioner, bounds: *const Rect, out: *mut [i32; 4]);

    /// the layer surface's place (x, y, w, h); if it reserves space, `work` shrinks.
    pub fn zp_layer_place(
        r: *const LayerRules,
        out_w: i32,
        out_h: i32,
        work: *mut Rect,
        rect: *mut [i32; 4],
    );

    /// starts `ctx.cmd`, records the uploads and rectangles, and ends it.
    /// returns `VkResult`.
    pub fn zp_record_frame(ctx: *const FrameCtx) -> i32;

    /// splits the request into `drm_mode_atomic` arrays; returns the object count. `n` at most `KMS_MAX`.
    pub fn zp_kms_arrays(props: *const KmsProp, n: u32, out: *mut KmsArrays) -> u32;
    /// hands the atomic request to the kernel: 0 or -errno.
    pub fn zp_kms_commit(req: *const KmsRequest) -> i32;
    /// decodes the flip events in the event stream; returns the count.
    pub fn zp_kms_parse(buf: *const u8, len: usize, out: *mut FlipEvent, max: u32) -> i32;
    /// reads pending flip events: the count, or -errno.
    pub fn zp_kms_events(fd: i32, out: *mut FlipEvent, max: u32) -> i32;
}

/// `wl_display` error codes.
pub const INVALID_OBJECT: u32 = 0;
pub const INVALID_METHOD: u32 = 1;
pub const NO_MEMORY: u32 = 2;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{cpu, reference};
    use proptest::prelude::*;

    #[allow(non_snake_case)]
    fn R(x1: i32, y1: i32, x2: i32, y2: i32) -> Rect {
        Rect { x1, y1, x2, y2 }
    }

    fn union(a: Rect, b: Rect) -> Rect {
        let mut out = R(-1, -1, -1, -1);
        unsafe { zp_rect_union(&mut out, &a, &b) };
        out
    }

    fn intersect(a: Rect, b: Rect) -> (u32, Rect) {
        let mut out = R(-1, -1, -1, -1);
        let hit = unsafe { zp_rect_intersect(&mut out, &a, &b) };
        (hit, out)
    }

    fn place(p: &Positioner, bounds: &Rect) -> [i32; 4] {
        let mut out = [0; 4];
        unsafe { zp_popup_place(p, bounds, &mut out) };
        out
    }

    fn any_rect() -> impl Strategy<Value = Rect> {
        let small = (-20..20i32, -20..20i32, -20..20i32, -20..20i32);
        let full = any::<(i32, i32, i32, i32)>();
        prop_oneof![small, full].prop_map(|(a, b, c, d)| R(a, b, c, d))
    }

    #[test]
    fn union_ignores_empty() {
        assert_eq!(union(R(0, 0, 0, 0), R(5, 6, 7, 8)), R(5, 6, 7, 8));
        assert_eq!(union(R(9, 9, 1, 1), R(3, 3, 3, 3)), R(0, 0, 0, 0));
    }

    #[test]
    fn intersect_disjoint_is_empty() {
        assert_eq!(
            intersect(R(0, 0, 10, 10), R(10, 0, 20, 10)),
            (0, R(0, 0, 0, 0))
        );
    }

    #[test]
    fn this_cpu_is_supported() {
        assert_eq!(cpu::check(), Ok(()));
    }

    #[test]
    fn kms_calls_report_errors() {
        let one = KmsProp {
            object: 1,
            prop: 2,
            value: 3,
        };
        let req = |fd, n| KmsRequest {
            fd,
            flags: 0,
            user: 0,
            props: &one,
            n,
        };
        unsafe {
            assert_eq!(zp_kms_commit(&req(-1, 1)), -libc::EBADF);
            assert_eq!(zp_kms_commit(&req(-1, 0)), -libc::EINVAL);
            assert_eq!(zp_kms_commit(&req(-1, KMS_MAX as u32 + 1)), -libc::EINVAL);
            let mut out = [FlipEvent::default(); 4];
            assert_eq!(zp_kms_events(-1, out.as_mut_ptr(), 4), -libc::EBADF);
            // empty pipe: nothing to read.
            let mut p = [0; 2];
            assert_eq!(libc::pipe2(p.as_mut_ptr(), libc::O_NONBLOCK), 0);
            assert_eq!(zp_kms_events(p[0], out.as_mut_ptr(), 4), 0);
            let event: [u32; 8] = [2, 32, 5, 0, 3, 250, 9, 41];
            libc::write(p[1], event.as_ptr().cast(), 32);
            assert_eq!(zp_kms_events(p[0], out.as_mut_ptr(), 4), 1);
            let want = FlipEvent {
                user: 5,
                time_ns: 3_000_250_000,
                sequence: 9,
                crtc: 41,
            };
            assert_eq!(out[0], want);
            libc::close(p[0]);
            libc::close(p[1]);
        }
    }

    proptest! {
        #[test]
        fn union_matches_reference(a in any_rect(), b in any_rect()) {
            prop_assert_eq!(union(a, b), reference::union(a, b));
        }

        #[test]
        fn intersect_matches_reference(a in any_rect(), b in any_rect()) {
            prop_assert_eq!(intersect(a, b), reference::intersect(a, b));
        }

        #[test]
        fn view_size_matches_reference(
            src in prop_oneof![
                Just(NO_SRC),
                (0..40i32, 0..40i32, 1..120i32, 1..120i32).prop_map(|(x, y, w, h)|
                    [x * 128, y * 128, w * 128, h * 128]),
                (0..=i32::MAX, 0..=i32::MAX, 1..=i32::MAX, 1..=i32::MAX)
                    .prop_map(|(x, y, w, h)| [x, y, w, h]),
            ],
            dst in prop_oneof![Just(NO_DST), (1..=i32::MAX, 1..=i32::MAX).prop_map(|(w, h)| [w, h])],
            scale in prop_oneof![1..4i32, 1..=i32::MAX],
            transform in 0..8i32,
            w in 1..200i32, h in 1..200i32,
        ) {
            let mut st = crate::surface::empty_state();
            (st.view_src, st.view_dst, st.scale, st.transform) = (src, dst, scale, transform);
            let mut out = [-7; 2];
            let code = unsafe { zp_view_size(&st, w, h, &mut out) };
            let got = if code == 0 { Ok(out) } else { Err(code) };
            prop_assert_eq!(got, reference::view_size(&st, w, h));
        }

        #[test]
        fn popup_place_matches_reference(
            size in (1..200i32, 1..200i32),
            rect in (-80..300i32, -80..300i32, 0..90i32, 0..90i32),
            offset in (-30..30i32, -30..30i32),
            anchor in 0..=8u32, gravity in 0..=8u32, adjust in 0..64u32,
            at in (-400..100i32, -400..100i32), out in (1..500i32, 1..500i32),
        ) {
            let p = Positioner {
                size: size.into(),
                anchor_rect: rect.into(),
                offset: offset.into(),
                anchor, gravity, adjust,
                reactive: 0,
                has_rect: 1,
            };
            let bounds = R(at.0, at.1, at.0 + out.0, at.1 + out.1);
            prop_assert_eq!(place(&p, &bounds), reference::popup_place(&p, bounds));
        }

        #[test]
        fn popup_place_survives_any_numbers(v in any::<[i32; 8]>(), b in any_rect(), adjust in 0..64u32) {
            let p = Positioner {
                size: [v[0].max(1), v[1].max(1)],
                anchor_rect: [v[2], v[3], v[4].max(0), v[5].max(0)],
                offset: [v[6], v[7]],
                anchor: 8, gravity: 5, adjust,
                reactive: 0,
                has_rect: 1,
            };
            prop_assert_eq!(place(&p, &b), reference::popup_place(&p, b));
        }

        #[test]
        fn layer_place_matches_reference(
            size in prop_oneof![
                (0..300i32, 0..300i32).prop_map(<[i32; 2]>::from),
                (0..=i32::MAX, Just(0)).prop_map(<[i32; 2]>::from),
            ],
            anchor in 0..16u32,
            zone in prop_oneof![Just(-1), Just(0), 1..300i32, any::<i32>()],
            margin in prop_oneof![[-20..60i32, -20..60i32, -20..60i32, -20..60i32], any::<[i32; 4]>()],
            work in (0..200i32, 0..200i32, 1..800i32, 1..800i32),
            out in (1..1400i32, 1..800i32),
        ) {
            let r = LayerRules { size, anchor, zone, margin };
            let work = R(work.0, work.1, work.0 + work.2, work.1 + work.3);
            let (mut left, mut rect) = (work, [-9; 4]);
            unsafe { zp_layer_place(&r, out.0, out.1, &mut left, &mut rect) };
            prop_assert_eq!((rect, left), reference::layer_place(&r, out, work));
            prop_assert!(left.x1 < left.x2 && left.y1 < left.y2);
        }

        #[test]
        fn request_arrays_match_reference(
            all in proptest::collection::vec((1..5u32, any::<u32>(), any::<u64>()), 0..=KMS_MAX),
        ) {
            let all: Vec<_> = all.iter().map(|&(object, prop, value)| KmsProp { object, prop, value })
                .collect();
            let mut got = Box::new(KmsArrays {
                objs: [7; KMS_MAX], counts: [7; KMS_MAX], props: [7; KMS_MAX], values: [7; KMS_MAX],
            });
            let mut want = got.clone();
            let n = unsafe { zp_kms_arrays(all.as_ptr(), all.len() as u32, &mut *got) };
            prop_assert_eq!(n, reference::kms_arrays(&all, &mut want));
            prop_assert_eq!(got, want);
        }

        #[test]
        fn events_match_reference(
            all in proptest::collection::vec(
                (0..5u32, prop_oneof![4 => Just(32u32), 1 => 0..80u32],
                 proptest::collection::vec(any::<u8>(), 24)),
                0..8,
            ),
            cut in 0..64usize,
            max in 0..9u32,
        ) {
            let mut buf = Vec::new();
            for (kind, len, body) in &all {
                buf.extend(kind.to_ne_bytes());
                buf.extend(len.to_ne_bytes());
                // body may be shorter or longer than the declared length.
                buf.extend(body.iter().cycle().take((*len as usize).clamp(8, 64) - 8));
            }
            buf.truncate(buf.len().saturating_sub(cut * (cut % 2)));
            let mut got = vec![FlipEvent::default(); max as usize + 1];
            let n = unsafe { zp_kms_parse(buf.as_ptr(), buf.len(), got.as_mut_ptr(), max) };
            let want = reference::kms_events(&buf, max as usize);
            prop_assert_eq!(&got[..n as usize], &want[..]);
            prop_assert_eq!(got[max as usize], FlipEvent::default(), "is not written past the limit");
        }

        #[test]
        fn copy_rows_matches_reference(
            row in 0..300usize, rows in 0..9usize,
            dpad in 0..41usize, spad in 0..41usize,
            doff in 0..32usize, soff in 0..32usize, seed in any::<u8>(),
        ) {
            let (ds, ss) = (row + dpad, row + spad);
            let src: Vec<u8> = (0..soff + ss * rows)
                .map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed)).collect();
            let mut want = vec![0xAAu8; doff + ds * rows + 64];
            let mut got = want.clone();
            reference::copy_rows(&mut want[doff..], &src[soff..], ds, ss, row, rows);
            unsafe {
                zp_copy_rows(got[doff..].as_mut_ptr(), src[soff..].as_ptr(), ds, ss, row, rows)
            };
            prop_assert_eq!(got, want);
        }
    }
}
