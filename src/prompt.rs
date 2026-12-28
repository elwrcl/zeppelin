//! permission question: when an unrecognized program asks for something sensitive, it appears on top.
//!
//! it never takes the keyboard, only answered with the mouse: an Enter pressed while typing can't grant permission.

use crate::abi::{Client, Rect};
use crate::content::{Content, Pixels, View};
use crate::identity::Identity;
use crate::permit::{Answer, Cap, Decision};
use crate::screens::OutputId;
use crate::server::Server;
use crate::shell::Stage;
use crate::stats::now_ns;
use crate::ui::{self, Canvas, FILL_NS, Theme};
use crate::vk::texture::Texture;
use crate::vk::{Gpu, Upload};
use std::collections::VecDeque;
use std::sync::Arc;

/// so a new question isn't clicked by accident.
const GUARD_NS: u64 = 400_000_000;
const WIDTH: i32 = 560;
const HEIGHT: i32 = 160;
const BUTTON: i32 = 30;

type Done = Box<dyn FnOnce(&mut Server, bool)>;

struct Question {
    who: Identity,
    cap: Cap,
    /// those waiting for the same answer.
    waiting: Vec<(*mut Client, Done)>,
}

#[derive(Default)]
pub struct Prompt {
    queue: VecDeque<Question>,
    /// the moment the front question appeared on screen.
    shown_ns: Option<u64>,
    /// its place on screen: x, y, w, h. `None` if there is no question.
    /// the screen it stands on; `rect` is on the common plane.
    pub(crate) output: Option<OutputId>,
    rect: Option<[i32; 4]>,
    buttons: Vec<(Answer, [i32; 4])>,
    hover: Option<(usize, u64)>,
    /// the mouse button pressed on it and the panel button.
    down: Option<(u32, Option<usize>)>,
    /// the given answer; applied at the start of the next frame.
    picked: Option<Answer>,
    theme: Option<Theme>,
    content: Option<Content>,
    /// what the picture in the texture was drawn for.
    painted: Option<(Option<usize>, u32)>,
}

fn label(a: Answer) -> &'static str {
    match a {
        Answer::Deny => "DENY",
        Answer::Once => "ONCE",
        Answer::Always => "ALWAYS",
        Answer::Never => "NEVER",
    }
}

fn wish(cap: Cap) -> &'static str {
    match cap {
        Cap::Capture => "WANTS TO CAPTURE YOUR SCREEN",
        Cap::ClipboardRead => "WANTS TO READ YOUR CLIPBOARD",
        Cap::Layer => "WANTS TO DRAW OVER YOUR DESKTOP",
    }
}

fn inside([x, y, w, h]: [i32; 4], px: f64, py: f64) -> bool {
    let (x, y, w, h) = (x as f64, y as f64, w as f64, h as f64);
    px >= x && py >= y && px < x + w && py < y + h
}

impl Prompt {
    pub fn is_open(&self) -> bool {
        !self.queue.is_empty()
    }

    /// the question's place on screen.
    pub fn rect(&self) -> Option<[i32; 4]> {
        self.rect
    }

    /// the button's center on screen.
    pub fn button_at(&self, answer: Answer) -> Option<(f64, f64)> {
        let [x, y, ..] = self.rect?;
        let (_, b) = self.buttons.iter().find(|b| b.0 == answer)?;
        let at = |a: i32, b: i32, size: i32| (a + b) as f64 + size as f64 / 2.0;
        Some((at(x, b[0], b[2]), at(y, b[1], b[3])))
    }

    fn covers(&self, x: f64, y: f64) -> bool {
        self.rect.is_some_and(|r| inside(r, x, y))
    }

    fn button_under(&self, x: f64, y: f64) -> Option<usize> {
        let [left, top, ..] = self.rect?;
        let (x, y) = (x - left as f64, y - top as f64);
        self.buttons.iter().position(|b| inside(b.1, x, y))
    }

    fn filled(&self, now: u64) -> f32 {
        let since = self.hover.map_or(0, |(_, at)| now.saturating_sub(at));
        (since as f32 / FILL_NS as f32).min(1.0)
    }

    /// the button is still filling.
    pub(crate) fn is_animating(&self) -> bool {
        self.hover.is_some() && self.filled(now_ns()) < 1.0
    }

    /// the front question changed.
    fn next(&mut self) {
        (self.shown_ns, self.hover, self.down) = (None, None, None);
        (self.theme, self.painted, self.picked) = (None, None, None);
    }

    /// the client's pending requests for this permission.
    pub(crate) fn waiting(&self, c: *mut Client, cap: Cap) -> usize {
        let mine = self.queue.iter().filter(|q| q.cap == cap);
        let waiting = mine.flat_map(|q| &q.waiting);
        waiting.filter(|w| w.0 == c).count()
    }

    /// a dead client no longer waits for an answer.
    pub(crate) fn forget_client(&mut self, c: *mut Client) -> bool {
        let first = self.queue.front().map(|q| (q.who.clone(), q.cap));
        for q in &mut self.queue {
            q.waiting.retain(|w| w.0 != c);
        }
        self.queue.retain(|q| !q.waiting.is_empty());
        let changed = first != self.queue.front().map(|q| (q.who.clone(), q.cap));
        if changed {
            self.next();
        }
        changed
    }

    /// the texture is from the old device.
    pub(crate) fn gpu_lost(&mut self) {
        (self.content, self.painted) = (None, None);
    }

    fn hide(&mut self) {
        (self.rect, self.shown_ns, self.output) = (None, None, None);
    }

    /// computes the place of the panel and its buttons.
    fn arrange(&mut self, stage: &Stage, top: i32) {
        let ((left, up), (out_w, out_h)) = (stage.corner, stage.size);
        let Some(q) = self.queue.front() else {
            (self.rect, self.output) = (None, None);
            return;
        };
        let w = WIDTH.min(out_w as i32 - 20).max(1);
        let y = (top + 12).min(out_h as i32 - HEIGHT).max(0);
        self.rect = Some([left + (out_w as i32 - w) / 2, up + y, w, HEIGHT]);
        self.output = Some(stage.id);
        let mut answers = vec![Answer::Deny, Answer::Once];
        if !q.who.program.is_empty() {
            answers.extend([Answer::Always, Answer::Never]);
        }
        let n = answers.len() as i32;
        let each = (w - 32 - 10 * (n - 1)) / n;
        let at = |i: i32| [16 + i * (each + 10), HEIGHT - 16 - BUTTON, each, BUTTON];
        self.buttons = answers.into_iter().zip((0..).map(at)).collect();
        self.shown_ns.get_or_insert_with(now_ns);
    }

    fn paint(&self, theme: &Theme, w: i32, h: i32, filled: f32) -> Canvas {
        let q = &self.queue[0];
        let mut c = Canvas::new(w, h);
        c.fill([0, 0, w, h], theme.bg);
        c.frame([0, 0, w, h], theme.lnm);
        c.corners([0, 0, w, h], 10, theme.fg);
        ui::title(&mut c, theme, "01 // PERMISSION");
        let room = (w - 32) as f32;
        let wish = wish(q.cap);
        let name = q.who.short().to_uppercase();
        let name = ui::HEAD.fit(&name, room - ui::HEAD.width(wish) - 10.0);
        let at = c.text(16.0, 50.0, ui::HEAD, theme.a4, &name);
        c.text(at + 10.0, 50.0, ui::HEAD, theme.fg, wish);
        let exe = q.who.exe.to_string_lossy();
        let tail = format!(" · PID {}", q.who.pid);
        let exe = ui::BODY.fit(&exe, room - ui::BODY.width(&tail));
        c.text(16.0, 76.0, ui::BODY, theme.fgd, &(exe + &tail));
        c.dots(16, 102, w - 32, theme.lnm);
        for (i, &(answer, r)) in self.buttons.iter().enumerate() {
            let on = self.hover.is_some_and(|h| h.0 == i);
            let filled = if on { filled } else { 0.0 };
            ui::button(&mut c, theme, r, label(answer), filled);
        }
        c
    }

    /// draws the panel onto the texture; leaves it alone if unchanged. the returned content is what goes on screen.
    pub(crate) fn content(
        &mut self,
        gpu: &Arc<Gpu>,
        uploads: &mut Vec<Upload>,
    ) -> Option<(&mut Content, [i32; 4])> {
        let rect @ [_, _, w, h] = self.rect?;
        let fits = |c: &Content| c.size() == (w as f64, h as f64);
        if !self.content.as_ref().is_some_and(fits) {
            // called while the gpu is idle: the old one can be deleted right away.
            let texture = Texture::new(gpu, w as u32, h as u32, true).ok()?;
            self.painted = None;
            self.content = Some(Content {
                pixels: Pixels::Copied(texture),
                view: View::PLAIN,
                damage: Rect::default(),
            });
        }
        let filled = self.filled(now_ns());
        let key = (self.hover.map(|h| h.0), filled.to_bits());
        if self.painted != Some(key) {
            let theme = *self.theme.get_or_insert_with(Theme::load);
            let canvas = self.paint(&theme, w, h, filled);
            let content = self.content.as_mut()?;
            let Pixels::Copied(texture) = &mut content.pixels else {
                return None;
            };
            texture.staging().copy_from_slice(&canvas.data);
            let whole = Rect {
                x1: 0,
                y1: 0,
                x2: w,
                y2: h,
            };
            uploads.push(texture.upload(whole));
            content.damage = whole;
            self.painted = Some(key);
        }
        Some((self.content.as_mut()?, rect))
    }
}

impl Server {
    /// `c` wants `cap`. if the decision is already known, `done` is called at once; otherwise when the user
    /// answers; it is never called if the client dies first.
    pub fn ask(
        &mut self,
        c: *mut Client,
        cap: Cap,
        done: impl FnOnce(&mut Server, bool) + 'static,
    ) {
        let who = self.identity(c).clone();
        let decision = self
            .permits
            .as_mut()
            .map_or(Decision::Allow, |p| p.decide(&who, cap));
        if decision != Decision::Ask {
            return done(self, decision == Decision::Allow);
        }
        let waiter = (c, Box::new(done) as Done);
        let same =
            |q: &&mut Question| (q.who.pid, q.who.started, q.cap) == (who.pid, who.started, cap);
        match self.prompt.queue.iter_mut().find(same) {
            Some(q) => q.waiting.push(waiter),
            None => self.prompt.queue.push_back(Question {
                who,
                cap,
                waiting: vec![waiter],
            }),
        }
        self.core.dirty = 1;
    }

    /// per frame: applies the answer given and computes the question's place.
    pub(crate) fn step_prompt(&mut self, size: (u32, u32)) {
        if let Some(answer) = self.prompt.picked.take()
            && let Some(q) = self.prompt.queue.pop_front()
        {
            self.prompt.next();
            if let Some(p) = &mut self.permits {
                p.answer(&q.who, q.cap, answer);
            }
            let allow = matches!(answer, Answer::Once | Answer::Always);
            for (_, done) in q.waiting {
                done(self, allow);
            }
            self.settle_questions();
            self.core.dirty = 1; // the surface underneath takes the mouse back
        }
        let stage = self.stage(self.prompt.output, size);
        let top = self.shell.as_ref().map_or(0, |s| s.free_top(stage.id));
        self.prompt.arrange(&stage, top);
        if self.picker.is_open() {
            self.prompt.hide(); // asked again when the picker closes
        }
        let at = self.seat.as_ref().and_then(|s| s.position());
        self.hover_prompt(at);
    }

    /// a new record may also have answered other questions waiting in line.
    fn settle_questions(&mut self) {
        for q in std::mem::take(&mut self.prompt.queue) {
            let decide = |p: &mut crate::permit::Permits| p.decide(&q.who, q.cap);
            match self.permits.as_mut().map_or(Decision::Allow, decide) {
                Decision::Ask => self.prompt.queue.push_back(q),
                d => {
                    for (_, done) in q.waiting {
                        done(self, d == Decision::Allow);
                    }
                }
            }
        }
    }

    /// does the question take the mouse at this point? the game doesn't take it while holding the mouse; an open picker always takes it.
    pub(crate) fn prompt_covers(&self, x: f64, y: f64) -> bool {
        if self.lock.is_locked() {
            return false; // they are not visible
        }
        self.picker.is_open() || !self.pins.iter().any(|p| p.active) && self.prompt.covers(x, y)
    }

    pub(crate) fn hover_prompt(&mut self, at: Option<(f64, f64)>) {
        let at = at.filter(|&(x, y)| self.prompt_covers(x, y));
        let now = at.and_then(|(x, y)| self.prompt.button_under(x, y));
        if now != self.prompt.hover.map(|h| h.0) {
            self.prompt.hover = now.map(|i| (i, now_ns()));
            self.core.dirty = 1;
        }
    }

    /// if the mouse button belongs to the question, `true`: clients don't see it.
    pub(crate) fn click_prompt(&mut self, at: Option<(f64, f64)>, button: u32, down: bool) -> bool {
        if self.lock.is_locked() {
            return false;
        }
        if self.picker.is_open() {
            self.click_picker(at, button, down);
            return true;
        }
        let at = at.filter(|&(x, y)| self.prompt_covers(x, y));
        let under = at.and_then(|(x, y)| self.prompt.button_under(x, y));
        let p = &mut self.prompt;
        if !down {
            let Some((_, start)) = p.down.filter(|d| d.0 == button) else {
                return false;
            };
            p.down = None;
            if let Some(i) = start.filter(|_| start == under) {
                p.picked = Some(p.buttons[i].0);
                self.core.dirty = 1;
            }
            return true;
        }
        if at.is_none() {
            return p.down.is_some();
        }
        const LEFT: u32 = 0x110;
        let ready = p.shown_ns.is_some_and(|t| now_ns() - t >= GUARD_NS);
        p.down = Some((button, under.filter(|_| ready && button == LEFT)));
        true
    }
}
