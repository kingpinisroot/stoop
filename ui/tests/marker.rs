//! The orb process on an X server without a screen: the marker shows up, lets clicks through, and leaves nothing behind.

use std::{
    fs,
    io::{BufRead, BufReader, Lines, Write},
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    thread::sleep,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use x11rb::{
    connection::Connection,
    protocol::{
        shape::{ConnectionExt as _, SK},
        xproto::{ConnectionExt as _, ImageFormat, MapState},
    },
    rust_connection::RustConnection,
};

const WIDTH: u16 = 1000;
const HEIGHT: u16 = 700;

struct Desk {
    server: Child,
    orb: Child,
    stdin: ChildStdin,
    events: Lines<BufReader<ChildStdout>>,
    x11: RustConnection,
    root: u32,
}

impl Drop for Desk {
    fn drop(&mut self) {
        for child in [&mut self.orb, &mut self.server] {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Desk {
    fn new() -> Option<Self> {
        let screen = format!("{WIDTH}x{HEIGHT}x24");
        let server = Command::new("Xvfb")
            .args(["-displayfd", "1", "-screen", "0", &screen, "-nolisten", "tcp", "-noreset"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn();
        let Ok(mut server) = server else {
            assert!(std::env::var_os("CI").is_none(), "Xvfb is missing");
            eprintln!("Skipped, because Xvfb is not installed");
            return None;
        };
        let number = BufReader::new(server.stdout.take().unwrap()).lines().next().unwrap().unwrap();
        let display = format!(":{number}");
        let (x11, screen) = x11rb::connect(Some(&display)).unwrap();
        let root = x11.setup().roots[screen].root;
        let mut orb = Command::new(env!("CARGO_BIN_EXE_stoop-ui"))
            .args(["orb", "850", "350"])
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("WAYLAND_SOCKET")
            .env("DISPLAY", display)
            .env("ICED_BACKEND", "tiny-skia")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let (stdin, stdout) = (orb.stdin.take().unwrap(), orb.stdout.take().unwrap());
        let mut desk = Self { server, orb, stdin, events: BufReader::new(stdout).lines(), x11, root };
        desk.say(r#"{"mood":"Acting","still":true,"level":0.0,"text":"","answer":null}"#);
        // It is there once its picture no longer changes.
        let (mut last, empty) = (desk.picture(), desk.picture());
        for _ in 0..100 {
            sleep(Duration::from_millis(300));
            let now = desk.picture();
            if now == last && now != empty {
                return Some(desk);
            }
            last = now;
        }
        panic!("The orb did not appear");
    }

    fn say(&mut self, line: &str) {
        writeln!(self.stdin, "{line}").unwrap();
    }

    fn mark(&mut self, id: u64, at: (f64, f64), to: Option<(f64, f64)>, late: bool) {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as u64;
        let desktop = serde_json::json!({ "x": 0, "y": 0, "width": WIDTH, "height": HEIGHT });
        let until = if late { now } else { now + 5000 };
        let mark = serde_json::json!({ "id": id, "at": at, "to": to, "desktop": desktop, "until": until, "pulse": true });
        self.say(&serde_json::json!({ "mark": mark }).to_string());
    }

    fn picture(&self) -> Vec<u8> {
        self.x11.get_image(ImageFormat::Z_PIXMAP, self.root, 0, 0, WIDTH, HEIGHT, u32::MAX).unwrap().reply().unwrap().data
    }

    /// Whether the marker covers this pixel, in its color
    fn is_marked(&self, x: i16, y: i16) -> bool {
        let pixel = self.x11.get_image(ImageFormat::Z_PIXMAP, self.root, x, y, 1, 1, u32::MAX).unwrap().reply().unwrap().data;
        pixel[..3] == [0xF0, 0x5C, 0xB0]
    }

    fn wait_for(&self, is_there: impl Fn(&Self) -> bool) {
        let start = Instant::now();
        while !is_there(self) {
            assert!(start.elapsed() < Duration::from_secs(5), "The marker did not appear");
        }
    }

    fn unmarked(&mut self) -> String {
        self.events.next().unwrap().unwrap()
    }

    /// Computing time in ticks of 10 ms, and how often any of its threads woke up
    fn work(&self) -> (u64, u64) {
        let folder = format!("/proc/{}", self.orb.id());
        let stat = fs::read_to_string(format!("{folder}/stat")).unwrap();
        let fields: Vec<_> = stat.rsplit(')').next().unwrap().split_whitespace().collect();
        let time = fields[11].parse::<u64>().unwrap() + fields[12].parse::<u64>().unwrap();
        let wakes = fs::read_dir(format!("{folder}/task")).unwrap().map(|task| {
            let status = fs::read_to_string(task.unwrap().path().join("status")).unwrap();
            let count = status.lines().find_map(|line| line.strip_prefix("voluntary_ctxt_switches:")).unwrap();
            count.trim().parse::<u64>().unwrap()
        });
        (time, wakes.sum())
    }

    fn is_asleep(&self) {
        // What just happened may take a moment to settle.
        sleep(Duration::from_millis(500));
        let before = self.work();
        sleep(Duration::from_secs(3));
        let after = self.work();
        println!("In 3 s: {} ticks, {} wakeups", after.0 - before.0, after.1 - before.1);
        assert_eq!(after, before, "It does something while idle");
    }
}

#[test]
fn the_marker_is_there_for_a_moment_and_then_costs_nothing() {
    let Some(mut desk) = Desk::new() else { return };
    let empty = desk.picture();
    let focus = desk.x11.get_input_focus().unwrap().reply().unwrap().focus;
    desk.is_asleep();

    // A click: a ring of 17 pixels around the spot
    desk.mark(1, (0.2, 0.5), None, false);
    let start = Instant::now();
    desk.wait_for(|desk| desk.is_marked(200, 350 - 16));
    assert!(!desk.is_marked(200, 350), "The target itself stays visible");
    let windows = desk.x11.query_tree(desk.root).unwrap().reply().unwrap().children;
    let marker = *windows.last().unwrap();
    assert!(desk.x11.get_geometry(marker).unwrap().reply().unwrap().width < 40);
    assert!(desk.x11.shape_get_rectangles(marker, SK::INPUT).unwrap().reply().unwrap().rectangles.is_empty(), "It takes clicks");
    assert_eq!(desk.x11.get_input_focus().unwrap().reply().unwrap().focus, focus);
    assert_eq!(desk.unmarked(), r#"{"unmarked":1}"#);
    // At this moment, not a little later.
    assert!(desk.picture() == empty, "Something of it is left");
    println!("A click was visible for about {} ms", start.elapsed().as_millis());
    assert_eq!(desk.x11.get_window_attributes(marker).unwrap().reply().unwrap().map_state, MapState::UNMAPPED);

    // A drag: both ends, and dots between them
    desk.mark(2, (0.1, 0.2), Some((0.5, 0.2)), false);
    desk.wait_for(|desk| desk.is_marked(100, 140 - 10) || desk.is_marked(100, 140 - 16));
    assert!((130..480).filter(|x| desk.is_marked(*x, 140)).count() >= 20);
    // The next one takes its place, and only that one is reported.
    desk.mark(3, (0.3, 0.8), None, false);
    assert_eq!(desk.unmarked(), r#"{"unmarked":3}"#);
    assert!(desk.picture() == empty);

    // Nobody waits for this one anymore, so it does not show up.
    desk.mark(4, (0.3, 0.8), None, true);
    assert_eq!(desk.unmarked(), r#"{"unmarked":4}"#);
    assert!(desk.picture() == empty);
    desk.is_asleep();
}
