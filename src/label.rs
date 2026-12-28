//! small text on the map: numbers, screen names, the search line. textures are kept.

use crate::abi::Rect;
use crate::content::{self, Content, Pixels, View};
use crate::screens::OutputId;
use crate::server::Server;
use crate::ui::{BODY, Canvas, HEAD, Theme};
use crate::vk::texture::Texture;
use crate::vk::{Gpu, Upload};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Label {
    /// position in the track; is it selected?
    Number(u32, bool),
    /// the screen's area at this position.
    Space(OutputId, u32),
    Output(OutputId),
    Prompt,
}

struct Entry {
    label: Label,
    text: String,
    theme: Theme,
    content: Content,
}

#[derive(Default)]
pub struct Labels(Vec<Entry>);

impl Labels {
    pub(crate) fn gpu_lost(&mut self) {
        self.0.clear();
    }
}

fn paint(label: Label, text: &str, t: &Theme, (w, h): (i32, i32)) -> Canvas {
    let mut c = Canvas::new(w, h);
    let center = |width: f32| ((w as f32 - width) / 2.0).max(1.0);
    match label {
        Label::Number(_, chosen) => {
            c.fill([0, 0, w, h], if chosen { t.a4 } else { t.bg });
            c.frame([0, 0, w, h], t.a4);
            let ink = if chosen { t.bg } else { t.fg };
            c.text(center(HEAD.width(text)), 3.0, HEAD, ink, text);
        }
        Label::Space(..) => {
            c.fill([0, 0, w, h], t.bg);
            c.frame([0, 0, w, h], t.lnm);
            c.text(center(BODY.width(text)), 5.0, BODY, t.fg, text);
        }
        Label::Output(_) => {
            c.text(1.0, 5.0, BODY, t.fg, text);
        }
        Label::Prompt => {
            c.fill([0, 0, w, h], t.bg);
            c.frame([0, 0, w, h], t.lnm);
            c.corners([0, 0, w, h], 8, t.fg);
            c.fill([14, h / 2 - 4, 8, 8], t.a1);
            if text.is_empty() {
                let hint = "TYPE TO FIND   ENTER GO   DRAG TO MOVE   ESC BACK";
                c.text(32.0, 11.0, BODY, t.fgd, hint);
            } else {
                let line = format!("{text}_");
                let line = BODY.fit(&line, w as f32 - 48.0);
                c.text(32.0, 11.0, BODY, t.fg, &line);
            }
        }
    }
    c
}

impl Server {
    /// the text's image; repainted if the text or theme changed.
    pub(crate) fn label_content(
        &mut self,
        gpu: &Arc<Gpu>,
        label: Label,
        size: (f64, f64),
        uploads: &mut Vec<Upload>,
    ) -> Option<&mut Content> {
        let shell = self.shell.as_ref()?;
        let (text, theme) = (shell.label_text(label), shell.map_theme());
        let size = (size.0.round().max(1.0), size.1.round().max(1.0));
        let known = self.labels.0.iter().position(|e| e.label == label);
        let known = known.filter(|&i| {
            let e = &self.labels.0[i];
            e.content.size() == size || {
                let old = self.labels.0.swap_remove(i);
                content::discard(self, old.content);
                false
            }
        });
        let (w, h) = (size.0 as i32, size.1 as i32);
        let whole = Rect {
            x1: 0,
            y1: 0,
            x2: w,
            y2: h,
        };
        let fresh = known.is_none();
        let i = match known {
            Some(i) => i,
            None => {
                let texture = Texture::new(gpu, w as u32, h as u32, false).ok()?;
                self.labels.0.push(Entry {
                    label,
                    text: String::new(),
                    theme,
                    content: Content {
                        pixels: Pixels::Copied(texture),
                        view: View::PLAIN,
                        damage: whole,
                    },
                });
                self.labels.0.len() - 1
            }
        };
        let e = &mut self.labels.0[i];
        if fresh || e.text != text || e.theme != theme {
            if let Pixels::Copied(texture) = &mut e.content.pixels {
                let canvas = paint(label, &text, &theme, (w, h));
                texture.staging().copy_from_slice(&canvas.data);
                uploads.push(texture.upload(whole));
            }
            e.content.damage = whole;
            (e.text, e.theme) = (text, theme);
        }
        Some(&mut e.content)
    }
}
