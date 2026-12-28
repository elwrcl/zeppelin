//! xdg-shell'in en az hali.

mod common;

use common::*;
use zeppelin::server::Server;

struct Setup {
    s: Box<Server>,
    c: RawClient,
    ids: Ids,
    buffer: u32,
    surface: u32,
    xdg: u32,
    top: u32,
}

/// a surface given the toplevel role, not yet committed.
fn setup() -> Setup {
    let (mut s, mut c) = pair();
    let ids = c.bind_all();
    let shm = Shm::new(4096);
    let pool = c.pool(&ids, &shm);
    let buffer = c.buffer(pool, 0, 32, 32, XRGB);
    let surface = c.surface(&ids);
    let (xdg, top) = (c.id(), c.id());
    c.send(ids.wm_base, 2, &[xdg, surface]);
    c.send(xdg, 1, &[top]);
    settle(&mut s);
    assert_eq!(error_of(&c.recv()), None);
    Setup {
        s,
        c,
        ids,
        buffer,
        surface,
        xdg,
        top,
    }
}

impl Setup {
    fn turn(&mut self) -> Vec<Msg> {
        settle(&mut self.s);
        self.c.recv()
    }

    /// makes the first commit and returns the configure serial.
    fn configure(&mut self) -> u32 {
        self.c.commit(self.surface);
        self.turn().last().unwrap().body[0]
    }

    fn map(&mut self) {
        let serial = self.configure();
        self.c.send(self.xdg, 4, &[serial]);
        self.c.attach(self.surface, self.buffer);
        self.c.commit(self.surface);
        assert_eq!(self.turn(), []);
        assert_eq!(self.s.toplevels().len(), 1);
    }
}

#[test]
fn initial_commit_gets_configure() {
    let mut t = setup();
    t.c.commit(t.surface);
    let m = t.turn();
    assert_eq!(m.len(), 2);
    assert_eq!(m[0], msg(t.top, 0, &[0, 0, 0]));
    assert_eq!((m[1].id, m[1].op, m[1].body.len()), (t.xdg, 0, 1));
    t.c.commit(t.surface);
    assert_eq!(t.turn(), [], "ikinci commit yeni configure istemez");
}

#[test]
fn maps_after_ack_and_buffer() {
    let mut t = setup();
    let mut title = string("merhaba");
    t.c.send(t.top, 2, &title);
    title = string("uygulama");
    t.c.send(t.top, 3, &title);
    let serial = t.configure();
    assert_eq!(t.s.toplevels().len(), 0);
    t.c.send(t.xdg, 4, &[serial]);
    t.c.attach(t.surface, t.buffer);
    t.c.commit(t.surface);
    assert_eq!(t.turn(), []);
    let tops = t.s.toplevels();
    assert_eq!(tops.len(), 1);
    assert_eq!(
        (tops[0].title.as_str(), tops[0].app_id.as_str()),
        ("merhaba", "uygulama")
    );
    assert_eq!(tops[0].surface, t.s.surfaces()[0]);
}

#[test]
fn buffer_before_ack_is_error() {
    let mut t = setup();
    t.c.attach(t.surface, t.buffer);
    t.c.commit(t.surface);
    assert_eq!(error_of(&t.turn()), Some((t.xdg, 3)));

    let mut t = setup();
    t.configure();
    t.c.attach(t.surface, t.buffer);
    t.c.commit(t.surface);
    assert_eq!(error_of(&t.turn()), Some((t.xdg, 3)));
}

#[test]
fn unknown_serial_is_error() {
    let mut t = setup();
    let serial = t.configure();
    t.c.send(t.xdg, 4, &[serial + 1]);
    assert_eq!(error_of(&t.turn()), Some((t.xdg, 4)));
}

#[test]
fn each_configure_can_be_acked() {
    let mut t = setup();
    let first = t.configure();
    t.c.send(t.top, 9, &[]); // set_maximized: a new configure with the same size
    let second = t.turn().last().unwrap().body[0];
    t.c.send(t.xdg, 4, &[first]);
    t.c.send(t.xdg, 4, &[second]);
    assert_eq!(t.turn(), []);
    t.c.send(t.xdg, 4, &[first]);
    assert_eq!(error_of(&t.turn()), Some((t.xdg, 4)));
}

#[test]
fn second_role_is_error() {
    let mut t = setup();
    let id = t.c.id();
    t.c.send(t.ids.wm_base, 2, &[id, t.surface]);
    assert_eq!(error_of(&t.turn()), Some((t.ids.wm_base, 0)));

    let mut t = setup();
    let id = t.c.id();
    t.c.send(t.xdg, 1, &[id]);
    assert_eq!(error_of(&t.turn()), Some((t.xdg, 2)));
}

#[test]
fn surface_with_content_cannot_get_a_role() {
    let mut t = setup();
    let bare = t.c.surface(&t.ids);
    t.c.attach(bare, t.buffer);
    t.c.commit(bare);
    let id = t.c.id();
    t.c.send(t.ids.wm_base, 2, &[id, bare]);
    assert_eq!(error_of(&t.turn()), Some((t.ids.wm_base, 4)));
}

#[test]
fn commit_without_role_object_is_error() {
    let mut t = setup();
    let surface = t.c.surface(&t.ids);
    let xdg = t.c.id();
    t.c.send(t.ids.wm_base, 2, &[xdg, surface]);
    t.c.commit(surface);
    assert_eq!(error_of(&t.turn()), Some((xdg, 1)));
}

#[test]
fn null_buffer_unmaps_and_window_can_return() {
    let mut t = setup();
    t.map();
    t.c.attach(t.surface, 0);
    t.c.commit(t.surface);
    t.turn();
    assert_eq!(t.s.toplevels().len(), 0);
    t.map();
}

#[test]
fn popup_is_dismissed() {
    let mut t = setup();
    let surface = t.c.surface(&t.ids);
    let (xdg, pos, popup) = (t.c.id(), t.c.id(), t.c.id());
    t.c.send(t.ids.wm_base, 2, &[xdg, surface]);
    t.c.send(t.ids.wm_base, 1, &[pos]);
    t.c.send(pos, 1, &[10, 10]);
    t.c.send(pos, 2, &[0, 0, 1, 1]);
    t.c.send(xdg, 2, &[popup, t.xdg, pos]);
    t.c.commit(surface);
    assert_eq!(t.turn(), [msg(popup, 1, &[])]);
    for id in [popup, xdg, surface, pos] {
        t.c.send(id, 0, &[]);
    }
    assert_eq!(t.turn(), [popup, xdg, surface, pos].map(delete_id));
    t.map();
}

#[test]
fn close_reaches_the_client() {
    let mut t = setup();
    t.map();
    t.s.close_toplevels();
    assert_eq!(t.turn(), [msg(t.top, 1, &[])]);
}

#[test]
fn orderly_teardown() {
    let mut t = setup();
    t.map();
    for id in [t.top, t.xdg, t.surface, t.ids.wm_base] {
        t.c.send(id, 0, &[]);
    }
    assert_eq!(error_of(&t.turn()), None);
    assert_eq!((t.s.toplevels().len(), t.s.surfaces().len()), (0, 0));
}

#[test]
fn wrong_teardown_order_is_error() {
    for (which, code) in [(0, 4), (1, 6), (2, 1)] {
        let mut t = setup();
        t.map();
        let id = [t.surface, t.xdg, t.ids.wm_base][which];
        t.c.send(id, 0, &[]);
        assert_eq!(error_of(&t.turn()), Some((id, code)));
        assert_eq!((t.s.client_count(), t.s.surfaces().len()), (0, 0));
    }
}

/// X11 programs' broken size hints arrive through satellite unchanged.
#[test]
fn negative_size_limits_mean_no_limit() {
    let mut t = setup();
    t.c.send(t.top, 8, &[-1i32 as u32, -5i32 as u32]);
    t.c.send(t.top, 7, &[-1i32 as u32, 0]);
    t.map();
    assert_eq!(error_of(&t.turn()), None);
}
