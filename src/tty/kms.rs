//! screen hardware: finds connectors, picks a controller and plane for each, builds the request.

use crate::abi::{KmsProp, KmsRequest};
use crate::asm::zp_kms_commit;
use crate::backend::{Mode, OutputInfo};
use drm::Device as _;
use drm::buffer::{self, DrmFourcc, DrmModifier};
use drm::control::{self, Device as _, FbCmd2Flags, ResourceHandle, connector, framebuffer};
use std::collections::HashMap;
use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};

pub const NONBLOCK: u32 = 0x200;
pub const ALLOW_MODESET: u32 = 0x400;
pub const FLIP_EVENT: u32 = 0x01;
pub const TEST_ONLY: u32 = 0x100;

/// the controllers a connected connector can be driven by, as an index mask.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Wire {
    pub crtcs: u32,
    /// the index of the controller it is driven by now: if it stays the same, the screen doesn't go dark.
    pub current: Option<usize>,
}

/// which controller and primary plane per connector; `None` if not enough. the match that opens the most
/// screens, and on a tie the one closest to today's.
pub fn assign(wires: &[Wire], planes: &[u32]) -> Vec<Option<(usize, usize)>> {
    let mut search = Search {
        wires,
        planes,
        now: vec![None; wires.len()],
        best: vec![None; wires.len()],
        score: None,
    };
    search.go(0, (0, 0), (0, 0));
    search.best
}

/// tries the connectors in order; the numbers are small (a few screens at most).
struct Search<'a> {
    wires: &'a [Wire],
    planes: &'a [u32],
    now: Vec<Option<(usize, usize)>>,
    best: Vec<Option<(usize, usize)>>,
    /// the screens opened and the number that stay in place.
    score: Option<(usize, usize)>,
}

impl Search<'_> {
    fn go(&mut self, i: usize, used: (u32, u32), score: (usize, usize)) {
        let left = self.wires.len() - i;
        if self
            .score
            .is_some_and(|b| b >= (score.0 + left, score.1 + left))
        {
            return; // nothing better comes out of here
        }
        let Some(w) = self.wires.get(i).copied() else {
            (self.score, self.best) = (Some(score), self.now.clone());
            return;
        };
        for c in (0..32).filter(|&c| w.crtcs >> c & 1 != 0 && used.0 >> c & 1 == 0) {
            for p in 0..self.planes.len().min(32) {
                if self.planes[p] >> c & 1 != 0 && used.1 >> p & 1 == 0 {
                    self.now[i] = Some((c, p));
                    let used = (used.0 | 1 << c, used.1 | 1 << p);
                    let stays = (w.current == Some(c)) as usize;
                    self.go(i + 1, used, (score.0 + 1, score.1 + stays));
                }
            }
        }
        self.now[i] = None;
        self.go(i + 1, used, score);
    }
}

/// is it the computer's own screen?
fn is_internal(name: &str) -> bool {
    ["LVDS-", "eDP-", "DSI-"]
        .iter()
        .any(|p| name.starts_with(p))
}

/// screens under the lid: when the lid is closed and an external screen is plugged in, the computer's own
/// screen. without an external screen the decision is logind's (sleep), and the screen stays on.
fn under_the_lid<'a>(names: &[&'a str], closed: bool) -> Vec<&'a str> {
    let external = names.iter().any(|n| !is_internal(n));
    let covered = names
        .iter()
        .filter(|n| closed && external && is_internal(n));
    covered.copied().collect()
}

/// the index of the mode to use from the screen's modes. `preferred`: the screen's preferred one.
pub fn choose_mode(modes: &[Mode], preferred: Option<usize>, asked: Option<Mode>) -> Option<usize> {
    let of_size = |a: Mode| {
        let same = modes.iter().enumerate();
        let same = same.filter(move |(_, m)| (m.width, m.height) == (a.width, a.height));
        match a.mhz {
            0 => same.max_by_key(|(i, m)| (m.mhz, usize::MAX - i)),
            hz => same.min_by_key(|(_, m)| m.mhz.abs_diff(hz)),
        }
    };
    let largest = || {
        let all = modes.iter().enumerate();
        all.max_by_key(|(i, m)| (m.width as u64 * m.height as u64, m.mhz, usize::MAX - i))
    };
    let asked = asked.and_then(of_size).map(|(i, _)| i);
    asked.or(preferred).or_else(|| largest().map(|(i, _)| i))
}

/// `/dev/dri/cardN`; the session opens the file.
pub struct Card(OwnedFd);

impl AsFd for Card {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}

impl drm::Device for Card {}
impl control::Device for Card {}

/// properties of an object: name -> number and current value.
type Props = HashMap<String, (u32, u64)>;

struct Plane {
    id: u32,
    primary: bool,
    cursor: bool,
    crtcs: u32,
    /// layouts that can be scanned for `XRGB8888`; if not given, linear only.
    modifiers: Vec<u64>,
    props: Props,
}

struct Crtc {
    id: u32,
    props: Props,
}

struct Connector {
    id: u32,
    wire: Wire,
    props: Props,
    info: OutputInfo,
    modes: Vec<control::Mode>,
    preferred: Option<usize>,
}

/// what was chosen to open a screen.
#[derive(Clone, Debug, PartialEq)]
pub struct Plan {
    pub info: OutputInfo,
    pub connector: u32,
    pub crtc: u32,
    pub plane: u32,
    pub mode: control::Mode,
    /// layouts the plane scans.
    pub modifiers: Vec<u64>,
    /// the color table's size; 0: no table.
    pub lut_size: u32,
    /// the controller has a cursor layer.
    pub cursor: bool,
    /// the card scales a mode smaller than the panel's own: the connector's `scaling mode` property.
    scaling: Option<u32>,
    /// a layer on top of the primary plane, under the cursor.
    pub overlay: Option<Overlay>,
    ids: Ids,
}

/// a layer that can scan the program's buffer scaled.
#[derive(Clone, Debug, PartialEq)]
pub struct Overlay {
    plane: u32,
    pub modifiers: Vec<u64>,
    fb: u32,
    crtc: u32,
    rect: [u32; 8],
}

const RECT: [&str; 8] = [
    "SRC_X", "SRC_Y", "SRC_W", "SRC_H", "CRTC_X", "CRTC_Y", "CRTC_W", "CRTC_H",
];

/// numbers of the properties used.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Ids {
    connector_crtc: u32,
    mode: u32,
    active: u32,
    lut: u32,
    fb: u32,
    plane_crtc: u32,
    /// Kaynak x, y, en, boy; hedef x, y, en, boy.
    rect: [u32; 8],
}

/// the hardware's current state.
pub struct Scan {
    planes: Vec<Plane>,
    crtcs: Vec<Crtc>,
    connectors: Vec<Connector>,
}

fn say(what: &'static str) -> impl Fn(io::Error) -> String {
    move |e| format!("{what}: {e}")
}

impl Card {
    pub fn new(fd: OwnedFd) -> Result<Card, String> {
        let card = Card(fd);
        for cap in [
            drm::ClientCapability::UniversalPlanes,
            drm::ClientCapability::Atomic,
        ] {
            card.set_client_capability(cap, true)
                .map_err(|e| format!("this display driver has no {cap:?} support: {e}"))?;
        }
        Ok(card)
    }

    pub fn raw_fd(&self) -> i32 {
        self.0.as_raw_fd()
    }

    fn props<T: ResourceHandle>(&self, handle: T) -> io::Result<Props> {
        let mut out = Props::new();
        for (&id, &value) in self.get_properties(handle)?.iter() {
            let name = self.get_property(id)?.name().to_string_lossy().into_owned();
            out.insert(name, (id.into(), value));
        }
        Ok(out)
    }

    /// reads the connected screens, controllers and planes.
    pub fn scan(&self) -> Result<Scan, String> {
        let all = self.resource_handles().map_err(say("DRM resources"))?;
        let mask = |filter| {
            let mine = all.filter_crtcs(filter);
            let crtcs = all.crtcs().iter().enumerate();
            crtcs.fold(0u32, |m, (i, c)| m | (mine.contains(c) as u32) << i)
        };
        let mut planes = Vec::new();
        for id in self.plane_handles().map_err(say("DRM planes"))? {
            let info = self.get_plane(id).map_err(say("DRM plane"))?;
            let props = self.props(id).map_err(say("DRM plane"))?;
            const PRIMARY: u64 = 1;
            const CURSOR: u64 = 2;
            planes.push(Plane {
                id: id.into(),
                primary: props.get("type").is_some_and(|t| t.1 == PRIMARY),
                cursor: props.get("type").is_some_and(|t| t.1 == CURSOR),
                crtcs: mask(info.possible_crtcs()),
                modifiers: self.modifiers(&props),
                props,
            });
        }
        let mut crtcs = Vec::new();
        for &id in all.crtcs() {
            crtcs.push(Crtc {
                id: id.into(),
                props: self.props(id).map_err(say("DRM CRTC"))?,
            });
        }
        let mut connectors = Vec::new();
        for &id in all.connectors() {
            // one connector failing to read doesn't block the others.
            let Ok(info) = self.get_connector(id, true) else {
                continue;
            };
            let props = self.props(id).unwrap_or_default();
            let mut can = 0;
            for &e in info.encoders() {
                can |= self.get_encoder(e).map_or(0, |e| mask(e.possible_crtcs()));
            }
            let on = props.get("CRTC_ID").map_or(0, |p| p.1);
            let wire = Wire {
                crtcs: can,
                current: crtcs.iter().position(|c| c.id as u64 == on),
            };
            let connected = info.state() == connector::State::Connected;
            let mut modes = if connected {
                info.modes().to_vec()
            } else {
                Vec::new()
            };
            if props.contains_key("scaling mode") {
                let smaller = modes.first().map(scaled_modes);
                modes.extend(smaller.unwrap_or_default());
            }
            let edid = props.get("EDID").filter(|p| p.1 != 0);
            let edid = edid.and_then(|p| self.get_property_blob(p.1).ok());
            let (make, model, serial) = edid.as_deref().and_then(identify).unwrap_or_default();
            let mm = info.size().unwrap_or((0, 0));
            let kind = control::ModeTypeFlags::PREFERRED;
            connectors.push(Connector {
                id: id.into(),
                wire,
                props,
                info: OutputInfo {
                    name: format!("{}-{}", info.interface().as_str(), info.interface_id()),
                    make,
                    model,
                    serial,
                    mm: (mm.0 as i32, mm.1 as i32),
                    ..OutputInfo::default()
                },
                preferred: modes.iter().position(|m| m.mode_type().contains(kind)),
                modes,
            });
        }
        Ok(Scan {
            planes,
            crtcs,
            connectors,
        })
    }

    /// `IN_FORMATS`: the format and layout pairs the plane scans.
    fn modifiers(&self, props: &Props) -> Vec<u64> {
        let blob = props.get("IN_FORMATS").filter(|p| p.1 != 0);
        let blob = blob.and_then(|p| self.get_property_blob(p.1).ok());
        let found = blob.and_then(|b| in_formats(&b, DrmFourcc::Xrgb8888 as u32));
        found.unwrap_or_else(|| vec![0])
    }

    /// Atomic istek: 0 ya da -errno.
    pub fn commit(&self, props: &[KmsProp], flags: u32, user: u64) -> i32 {
        let request = KmsRequest {
            fd: self.raw_fd(),
            flags,
            user,
            props: props.as_ptr(),
            n: props.len() as u32,
        };
        unsafe { zp_kms_commit(&request) }
    }

    pub fn mode_blob(&self, mode: &control::Mode) -> Result<u64, String> {
        let blob = self.create_property_blob(mode).map_err(say("mode"))?;
        Ok(blob.into())
    }

    pub fn lut_blob(&self, table: &[crate::gamma::Entry]) -> Result<u64, String> {
        let blob = self.create_property_blob(table);
        blob.map(u64::from).map_err(say("gamma"))
    }

    pub fn free_blob(&self, blob: u64) {
        let _ = self.destroy_property_blob(blob);
    }

    /// dmabuf'u taranabilir yapar.
    pub fn framebuffer(&self, a: &crate::dmabuf::Attributes) -> Result<u32, String> {
        let [plane] = a.planes.as_slice() else {
            return Err("only single plane buffers can be scanned out".into());
        };
        let handle = self
            .prime_fd_to_buffer(plane.fd.as_fd())
            .map_err(say("GEM import"))?;
        let image = Scanned {
            size: (a.width as u32, a.height as u32),
            format: DrmFourcc::try_from(a.format).map_err(|e| e.to_string())?,
            modifier: a.modifier,
            pitch: plane.stride,
            offset: plane.offset,
            handle,
        };
        let fb = self.add_planar_framebuffer(&image, FbCmd2Flags::MODIFIERS);
        // the framebuffer memory is kept by itself.
        let _ = self.close_buffer(handle);
        fb.map(u32::from).map_err(say("framebuffer"))
    }

    pub fn free_framebuffer(&self, fb: u32) {
        if let Some(fb) = control::from_u32::<framebuffer::Handle>(fb) {
            let _ = self.destroy_framebuffer(fb);
        }
    }
}

/// what `add_planar_framebuffer` wants.
struct Scanned {
    size: (u32, u32),
    format: DrmFourcc,
    modifier: u64,
    pitch: u32,
    offset: u32,
    handle: buffer::Handle,
}

impl buffer::PlanarBuffer for Scanned {
    fn size(&self) -> (u32, u32) {
        self.size
    }
    fn format(&self) -> DrmFourcc {
        self.format
    }
    fn modifier(&self) -> Option<DrmModifier> {
        Some(self.modifier.into())
    }
    fn pitches(&self) -> [u32; 4] {
        [self.pitch, 0, 0, 0]
    }
    fn handles(&self) -> [Option<buffer::Handle>; 4] {
        [Some(self.handle), None, None, None]
    }
    fn offsets(&self) -> [u32; 4] {
        [self.offset, 0, 0, 0]
    }
}

/// the layouts of a format from the `drm_format_modifier_blob`; `None` if it is broken.
fn in_formats(blob: &[u8], format: u32) -> Option<Vec<u64>> {
    let u32_at = |at: usize| Some(u32::from_ne_bytes(blob.get(at..at + 4)?.try_into().ok()?));
    let u64_at = |at: usize| Some(u64::from_ne_bytes(blob.get(at..at + 8)?.try_into().ok()?));
    let (n_formats, formats) = (u32_at(8)? as usize, u32_at(12)? as usize);
    let (n_modifiers, modifiers) = (u32_at(16)? as usize, u32_at(20)? as usize);
    let index = (0..n_formats).find(|i| u32_at(formats + i * 4) == Some(format))?;
    let mut out = Vec::new();
    for i in 0..n_modifiers {
        // u64 format mask, u32 the mask's first format, u32 empty, u64 layout.
        let at = modifiers + i * 24;
        let (mask, first) = (u64_at(at)?, u32_at(at + 8)? as usize);
        let bit = index.checked_sub(first).filter(|&b| b < 64);
        if bit.is_some_and(|b| mask >> b & 1 != 0) {
            out.push(u64_at(at + 16)?);
        }
    }
    Some(out)
}

/// manufacturer (PNP code), model and serial from the EDID.
fn identify(edid: &[u8]) -> Option<(String, String, Option<String>)> {
    if edid.len() < 128 || edid[..8] != [0, 255, 255, 255, 255, 255, 255, 0] {
        return None;
    }
    let id = u16::from_be_bytes([edid[8], edid[9]]);
    let letter = |shift: u16| (b'@' + (id >> shift & 31) as u8) as char;
    let make: String = [10, 5, 0].map(letter).iter().collect();
    // four 18-byte descriptors: 0xfc model name, 0xff serial.
    let text = |tag: u8| {
        let all = edid[54..126].chunks(18);
        let mut mine = all.filter(|d| d[..3] == [0; 3] && d[3] == tag);
        let raw = mine.next()?[5..].split(|&b| b == b'\n').next()?;
        let text = String::from_utf8_lossy(raw).trim().to_owned();
        Some(text).filter(|t| !t.is_empty())
    };
    let code = u16::from_le_bytes([edid[10], edid[11]]);
    let model = text(0xfc).unwrap_or_else(|| format!("0x{code:04X}"));
    Some((make, model, text(0xff)))
}

/// modes smaller than the panel that the card may enlarge. the kernel doesn't list these, but it accepts
/// them at the panel's refresh rate: the panel's blanking and rate are kept.
fn scaled_modes(native: &control::Mode) -> Vec<control::Mode> {
    const SIZES: [(u16, u16); 9] = [
        (1600, 900),
        (1440, 900),
        (1280, 960),
        (1280, 800),
        (1280, 768),
        (1280, 720),
        (1024, 768),
        (800, 600),
        (640, 480),
    ];
    let raw = drm_ffi::drm_mode_modeinfo::from(*native);
    let smaller = |s: &&(u16, u16)| {
        s.0 <= raw.hdisplay && s.1 <= raw.vdisplay && **s != (raw.hdisplay, raw.vdisplay)
    };
    let make = |&(w, h): &(u16, u16)| {
        let (dw, dh) = (raw.hdisplay - w, raw.vdisplay - h);
        let (htotal, vtotal) = (raw.htotal - dw, raw.vtotal - dh);
        let pixels = |h: u16, v: u16| h as u64 * v as u64;
        let clock = raw.clock as u64 * pixels(htotal, vtotal);
        let clock = clock.div_ceil(pixels(raw.htotal, raw.vtotal).max(1));
        let mut name = [0; 32];
        for (to, c) in name.iter_mut().zip(format!("{w}x{h}").bytes()) {
            *to = c as _;
        }
        control::Mode::from(drm_ffi::drm_mode_modeinfo {
            clock: clock as u32,
            hdisplay: w,
            hsync_start: raw.hsync_start - dw,
            hsync_end: raw.hsync_end - dw,
            htotal,
            vdisplay: h,
            vsync_start: raw.vsync_start - dh,
            vsync_end: raw.vsync_end - dh,
            vtotal,
            type_: 0,
            name,
            ..raw
        })
    };
    SIZES.iter().filter(smaller).map(make).collect()
}

/// the mode's refresh rate, in millihertz.
fn mhz(m: &control::Mode) -> u32 {
    let (total, lines) = (m.hsync().2 as u64, m.vsync().2 as u64);
    if total == 0 || lines == 0 {
        return m.vrefresh() * 1000;
    }
    let mut rate = m.clock() as u64 * 1_000_000 / total * 10 / lines;
    if m.flags().contains(control::ModeFlags::INTERLACE) {
        rate *= 2;
    }
    if m.flags().contains(control::ModeFlags::DBLSCAN) {
        rate /= 2;
    }
    ((rate + 5) / 10) as u32
}

fn plain(m: &control::Mode) -> Mode {
    Mode {
        width: m.size().0 as u32,
        height: m.size().1 as u32,
        mhz: mhz(m),
    }
}

impl Scan {
    /// names of the connected connectors.
    pub fn connected(&self) -> Vec<String> {
        let on = self.connectors.iter().filter(|c| !c.modes.is_empty());
        on.map(|c| c.info.name.clone()).collect()
    }

    /// the ones to open from the connected screens; `config` gives the ones to close and the mode. the second
    /// value is the names of those that couldn't be opened for lack of room.
    pub fn plan(
        &self,
        config: &[crate::config::OutputConfig],
        lid_closed: bool,
    ) -> (Vec<Plan>, Vec<String>) {
        let connected = self.connectors.iter().filter(|c| !c.modes.is_empty());
        let names: Vec<_> = connected.map(|c| c.info.name.as_str()).collect();
        let covered = under_the_lid(&names, lid_closed);
        let wanted: Vec<_> = (self.connectors.iter())
            .filter(|c| !c.modes.is_empty() && !covered.contains(&c.info.name.as_str()))
            .map(|c| (c, crate::screens::config_of(&c.info, config)))
            .filter(|(_, o)| !o.is_some_and(|o| o.off))
            .collect();
        let wires: Vec<_> = wanted.iter().map(|(c, _)| c.wire).collect();
        let primary: Vec<_> = self.planes.iter().filter(|p| p.primary).collect();
        let masks: Vec<_> = primary.iter().map(|p| p.crtcs).collect();
        let (mut plans, mut left) = (Vec::new(), Vec::new());
        for ((c, o), got) in wanted.iter().zip(assign(&wires, &masks)) {
            let has_cursor = |c: usize| {
                let mut all = self.planes.iter();
                all.any(|p| p.cursor && p.crtcs >> c & 1 != 0)
            };
            let cursor = got.is_some_and(|(c, _)| has_cursor(c));
            let Some((crtc, plane)) = got.map(|(c, p)| (&self.crtcs[c], primary[p])) else {
                left.push(c.info.name.clone());
                continue;
            };
            let modes: Vec<Mode> = c.modes.iter().map(plain).collect();
            let asked = o.and_then(|o| o.mode);
            let Some(at) = choose_mode(&modes, c.preferred, asked) else {
                continue;
            };
            let id = |props: &Props, name: &str| props.get(name).map_or(0, |p| p.0);
            let on = got.map_or(0, |(c, _)| c);
            // only this screen's possible layer: a shared one would be requested by two screens at once.
            let above = |p: &&Plane| !p.primary && !p.cursor && p.crtcs == 1 << on;
            let overlay = self.planes.iter().find(above).map(|p| Overlay {
                plane: p.id,
                modifiers: p.modifiers.clone(),
                fb: id(&p.props, "FB_ID"),
                crtc: id(&p.props, "CRTC_ID"),
                rect: RECT.map(|n| id(&p.props, n)),
            });
            plans.push(Plan {
                info: OutputInfo {
                    mode: modes[at],
                    modes,
                    ..c.info.clone()
                },
                connector: c.id,
                crtc: crtc.id,
                plane: plane.id,
                mode: c.modes[at],
                modifiers: plane.modifiers.clone(),
                lut_size: match crtc.props.get("GAMMA_LUT") {
                    Some(_) => crtc.props.get("GAMMA_LUT_SIZE").map_or(0, |p| p.1 as u32),
                    None => 0,
                },
                cursor,
                scaling: c.props.get("scaling mode").map(|p| p.0),
                overlay,
                ids: Ids {
                    connector_crtc: id(&c.props, "CRTC_ID"),
                    mode: id(&crtc.props, "MODE_ID"),
                    active: id(&crtc.props, "ACTIVE"),
                    lut: id(&crtc.props, "GAMMA_LUT"),
                    fb: id(&plane.props, "FB_ID"),
                    plane_crtc: id(&plane.props, "CRTC_ID"),
                    rect: RECT.map(|n| id(&plane.props, n)),
                },
            });
        }
        (plans, left)
    }

    /// the request that closes everything left by someone else (kmscon, Ly, a previous compositor) that
    /// conflicts with `plans`; empty if not needed.
    pub fn cleanup(&self, plans: &[Plan]) -> Vec<KmsProp> {
        let mut out = Vec::new();
        let mut set = |object: u32, props: &Props, name: &str, value: u64| {
            if let Some(&(prop, now)) = props.get(name)
                && now != value
            {
                out.push(KmsProp {
                    object,
                    prop,
                    value,
                });
            }
        };
        let mut off = Vec::new();
        for c in &self.connectors {
            let Some(on) = c.wire.current.map(|i| &self.crtcs[i]) else {
                continue;
            };
            let kept = plans.iter().any(|p| (p.connector, p.crtc) == (c.id, on.id));
            if !kept {
                set(c.id, &c.props, "CRTC_ID", 0);
                off.push(on.id);
            }
        }
        for c in self.crtcs.iter().filter(|c| off.contains(&c.id)) {
            set(c.id, &c.props, "MODE_ID", 0);
            set(c.id, &c.props, "ACTIVE", 0);
        }
        for p in &self.planes {
            let on = p.props.get("CRTC_ID").map_or(0, |v| v.1) as u32;
            // the open screen's cursor and top layer are ours, see `sprite` and `direct`.
            let over = |q: &Plan| q.overlay.as_ref().is_some_and(|o| o.plane == p.id);
            let mine = |q: &Plan| q.plane == p.id || p.cursor || over(q);
            let kept = plans.iter().any(|q| q.crtc == on && mine(q));
            if !kept || off.contains(&on) {
                set(p.id, &p.props, "FB_ID", 0);
                set(p.id, &p.props, "CRTC_ID", 0);
            }
        }
        out
    }
}

impl Plan {
    pub fn size(&self) -> (u32, u32) {
        (self.info.mode.width, self.info.mode.height)
    }

    /// the request that puts a buffer on the screen. `mode`: the mode blob in a full setup.
    pub fn show(&self, fb: u32, mode: Option<u64>) -> Vec<KmsProp> {
        let ids = &self.ids;
        let prop = |object, prop, value| KmsProp {
            object,
            prop,
            value,
        };
        let Some(mode) = mode else {
            return vec![prop(self.plane, ids.fb, fb as u64)];
        };
        let (w, h) = (self.size().0 as u64, self.size().1 as u64);
        let mut out = vec![prop(self.connector, ids.connector_crtc, self.crtc as u64)];
        // cover the whole panel; the kernel's default leaves black bars on the sides.
        const FULL: u64 = 1;
        out.extend(self.scaling.map(|id| prop(self.connector, id, FULL)));
        out.extend([
            prop(self.crtc, ids.mode, mode),
            prop(self.crtc, ids.active, 1),
            prop(self.plane, ids.fb, fb as u64),
            prop(self.plane, ids.plane_crtc, self.crtc as u64),
        ]);
        // the source is 16.16 fixed point.
        let rect = [0, 0, w << 16, h << 16, 0, 0, w, h];
        out.extend(
            ids.rect
                .iter()
                .zip(rect)
                .map(|(&id, v)| prop(self.plane, id, v)),
        );
        out.extend(self.uncover()); // may be left over from someone else
        out
    }

    /// the request showing `fb` on the top layer. `src`: buffer pixels; `dst`: on screen.
    pub fn cover(&self, fb: u32, src: [f64; 4], dst: [i32; 4]) -> Vec<KmsProp> {
        let Some(o) = &self.overlay else {
            return Vec::new();
        };
        let prop = |prop, value| KmsProp {
            object: o.plane,
            prop,
            value,
        };
        let mut out = vec![prop(o.fb, fb as u64), prop(o.crtc, self.crtc as u64)];
        // the source is 16.16 fixed point; the target's place may be negative.
        let src = src.map(|v| (v * 65536.0).round() as u64);
        let dst = dst.map(|v| v as i64 as u64);
        let rect = src.into_iter().chain(dst);
        out.extend(o.rect.iter().zip(rect).map(|(&id, v)| prop(id, v)));
        out
    }

    /// the request that closes the top layer; empty if there's no layer.
    pub fn uncover(&self) -> Vec<KmsProp> {
        let Some(o) = &self.overlay else {
            return Vec::new();
        };
        let off = |prop| KmsProp {
            object: o.plane,
            prop,
            value: 0,
        };
        vec![off(o.fb), off(o.crtc)]
    }

    /// the request that sets the color table; with `blob` 0 it goes back to linear. empty on a screen with no table.
    pub fn colours(&self, blob: u64) -> Option<KmsProp> {
        (self.lut_size > 0).then_some(KmsProp {
            object: self.crtc,
            prop: self.ids.lut,
            value: blob,
        })
    }

    /// the request that turns the screen off.
    pub fn hide(&self) -> Vec<KmsProp> {
        let ids = &self.ids;
        [
            (self.connector, ids.connector_crtc),
            (self.crtc, ids.mode),
            (self.crtc, ids.active),
            (self.plane, ids.fb),
            (self.plane, ids.plane_crtc),
        ]
        .map(|(object, prop)| KmsProp {
            object,
            prop,
            value: 0,
        })
        .into_iter()
        .chain(self.uncover())
        .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn mode(width: u32, height: u32, mhz: u32) -> Mode {
        Mode { width, height, mhz }
    }

    #[test]
    fn preferred_mode_wins_unless_configured() {
        let all = [
            mode(1920, 1080, 60_000),
            mode(1920, 1080, 50_000),
            mode(1024, 768, 60_004),
            mode(1024, 768, 75_029),
            mode(2560, 1440, 30_000),
        ];
        let pick = |preferred, asked| choose_mode(&all, preferred, asked);
        assert_eq!(pick(Some(1), None), Some(1));
        assert_eq!(pick(None, None), Some(4), "if none is preferred, the largest");
        assert_eq!(
            pick(Some(0), Some(mode(1024, 768, 0))),
            Some(3),
            "if no rate is given, the fastest"
        );
        assert_eq!(
            pick(Some(0), Some(mode(1024, 768, 60_000))),
            Some(2),
            "the closest rate"
        );
        assert_eq!(
            pick(Some(0), Some(mode(800, 600, 0))),
            Some(0),
            "a mode that does not exist is ignored"
        );
        assert_eq!(choose_mode(&[], None, None), None);
    }

    #[test]
    fn panel_gets_smaller_modes_at_its_own_rate() {
        // the user's panel.
        let native = control::Mode::from(drm_ffi::drm_mode_modeinfo {
            clock: 72_330,
            hdisplay: 1366,
            hsync_start: 1398,
            hsync_end: 1430,
            htotal: 1526,
            vdisplay: 768,
            vsync_start: 771,
            vsync_end: 777,
            vtotal: 789,
            ..Default::default()
        });
        let all: Vec<Mode> = scaled_modes(&native).iter().map(plain).collect();
        let sizes: Vec<_> = all.iter().map(|m| (m.width, m.height)).collect();
        assert_eq!(
            sizes,
            [
                (1280, 768),
                (1280, 720),
                (1024, 768),
                (800, 600),
                (640, 480)
            ]
        );
        // the kernel rejects anything above 1 Hz.
        assert!(
            all.iter().all(|m| m.mhz.abs_diff(mhz(&native)) < 100),
            "{all:?}"
        );
    }

    /// brute force: the most screens that can be opened.
    fn most(wires: &[Wire], planes: &[u32], used: (u32, u32)) -> usize {
        let Some((w, rest)) = wires.split_first() else {
            return 0;
        };
        let mut best = most(rest, planes, used);
        for c in (0..8).filter(|c| w.crtcs >> c & 1 != 0 && used.0 >> c & 1 == 0) {
            for (p, mask) in planes.iter().enumerate() {
                if mask >> c & 1 != 0 && used.1 >> p & 1 == 0 {
                    best = best.max(1 + most(rest, planes, (used.0 | 1 << c, used.1 | 1 << p)));
                }
            }
        }
        best
    }

    #[test]
    fn lid_with_and_without_external() {
        let both = ["HDMI-A-1", "LVDS-1"];
        assert_eq!(under_the_lid(&both, true), ["LVDS-1"]);
        assert_eq!(under_the_lid(&both, false), [""; 0]);
        assert_eq!(
            under_the_lid(&["LVDS-1"], true),
            [""; 0],
            "uykuya logind karar verir"
        );
        assert_eq!(under_the_lid(&["HDMI-A-1"], true), [""; 0]);
    }

    #[test]
    fn edid_names_the_monitor() {
        let mut e = vec![0u8; 128];
        e[..8].copy_from_slice(&[0, 255, 255, 255, 255, 255, 255, 0]);
        e[8..12].copy_from_slice(&[0x10, 0xac, 0x7a, 0xa0]); // DEL
        let names: [(u8, &[u8]); 2] = [(0xfc, b"U2412M\n   "), (0xff, b"YMYH123\n")];
        for (i, (tag, name)) in names.iter().enumerate() {
            let at = 54 + 18 * (i + 1);
            e[at + 3] = *tag;
            e[at + 5..at + 5 + name.len()].copy_from_slice(name);
        }
        let want = ("DEL".into(), "U2412M".into(), Some("YMYH123".into()));
        assert_eq!(identify(&e), Some(want));
        assert_eq!(identify(&e[..100]), None);
        assert_eq!(identify(&[0; 128]), None);
    }

    #[test]
    fn plane_modifiers_are_read() {
        let mut b = Vec::new();
        // version, flag, 2 formats @24, 2 layouts @32
        for v in [1u32, 0, 2, 24, 2, 32, 0x1111, 0x34325258] {
            b.extend(v.to_ne_bytes());
        }
        for (mask, modifier) in [(0b11u64, 0u64), (0b10, 0x100_0000_0000_0001)] {
            b.extend(mask.to_ne_bytes());
            b.extend([0; 8]);
            b.extend(modifier.to_ne_bytes());
        }
        assert_eq!(
            in_formats(&b, 0x34325258),
            Some(vec![0, 0x100_0000_0000_0001])
        );
        assert_eq!(in_formats(&b, 0x1111), Some(vec![0]));
        assert_eq!(in_formats(&b, 7), None);
        assert_eq!(in_formats(&b[..50], 0x34325258), None, "half");
    }

    proptest! {
        #[test]
        fn every_connector_gets_a_crtc(
            wires in proptest::collection::vec((0..16u32, prop::option::of(0..4usize)), 0..4),
            planes in proptest::collection::vec(0..16u32, 0..5),
        ) {
            let wires: Vec<_> =
                wires.iter().map(|&(crtcs, current)| Wire { crtcs, current }).collect();
            let got = assign(&wires, &planes);
            prop_assert_eq!(got.len(), wires.len());
            let mut used = (0u32, 0u32);
            for (w, a) in wires.iter().zip(&got) {
                if let Some((c, p)) = *a {
                    prop_assert!(w.crtcs >> c & 1 != 0 && planes[p] >> c & 1 != 0);
                    prop_assert!(used.0 >> c & 1 == 0 && used.1 >> p & 1 == 0, "iki kez verildi");
                    used = (used.0 | 1 << c, used.1 | 1 << p);
                }
            }
            prop_assert_eq!(got.iter().flatten().count(), most(&wires, &planes, (0, 0)));
        }
    }

    #[test]
    fn working_outputs_stay_where_they_are() {
        // the user's hardware: three controllers, each with its own plane.
        let planes = [1, 2, 4];
        let wire = |current| Wire { crtcs: 7, current };
        assert_eq!(
            assign(&[wire(Some(1)), wire(Some(0))], &planes),
            [Some((1, 1)), Some((0, 0))]
        );
        assert_eq!(
            assign(&[wire(None), wire(Some(0))], &planes),
            [Some((1, 1)), Some((0, 0))]
        );
    }
}
