//! Microphone via PipeWire. The stream only lives while someone is speaking or hands-free is on.

use std::{cell::RefCell, error::Error, rc::Rc, thread, time::Duration};

use pipewire as pw;
use pw::spa::{
    param::{
        ParamType,
        audio::{AudioFormat, AudioInfoRaw},
    },
    pod::{Object, Pod, Value, serialize::PodSerializer},
    utils::{Direction, SpaTypes},
};

/// All models expect 16 kHz mono.
pub const RATE: u32 = 16_000;

pub struct Mic(pw::channel::Sender<()>);

impl Mic {
    /// `heard` gets the sound in small chunks, `failed` gets the reason for an end at most once.
    pub fn open(heard: impl FnMut(&[f32]) + 'static + Send, failed: impl FnOnce(String) + Send + 'static) -> Self {
        let (quit, stop) = pw::channel::channel();
        let run = move || {
            if let Err(e) = run(heard, stop) {
                failed(format!("The microphone is not available: {e}"));
            }
        };
        if let Err(e) = thread::Builder::new().name("microphone".into()).spawn(run) {
            eprintln!("No thread for the microphone: {e}");
        }
        Self(quit)
    }
}

impl Drop for Mic {
    fn drop(&mut self) {
        let _ = self.0.send(());
    }
}

fn run(mut heard: impl FnMut(&[f32]) + 'static, stop: pw::channel::Receiver<()>) -> Result<(), Box<dyn Error>> {
    pw::init();
    let mainloop = pw::main_loop::MainLoopRc::new(None)?;
    let context = pw::context::ContextRc::new(&mainloop, None)?;
    let core = context.connect_rc(None)?;
    let stream = pw::stream::StreamBox::new(
        &core,
        "stoop",
        pw::properties::properties! {
            *pw::keys::MEDIA_TYPE => "Audio",
            *pw::keys::MEDIA_CATEGORY => "Capture",
            *pw::keys::MEDIA_ROLE => "Communication",
            // This is how GNOME shows who is using the microphone.
            *pw::keys::APP_NAME => "stoop",
            *pw::keys::NODE_LATENCY => "512/16000",
        },
    )?;
    let mut samples = Vec::new();
    // If the stream breaks on its own, someone must find out. Otherwise hands-free would be deaf without saying so.
    let broken = Rc::new(RefCell::new(None));
    // The listener must be dropped before the stream (pipewire-rs #123), so it is declared below.
    let _listener = stream
        .add_local_listener::<()>()
        .state_changed({
            let (mainloop, broken) = (mainloop.clone(), broken.clone());
            move |_, (), _, new| {
                let why = match new {
                    pw::stream::StreamState::Error(e) => e,
                    pw::stream::StreamState::Unconnected => "PipeWire closed the stream".into(),
                    _ => return,
                };
                broken.borrow_mut().get_or_insert(why);
                mainloop.quit();
            }
        })
        .process(move |stream, ()| {
            while let Some(mut buffer) = stream.dequeue_buffer() {
                let Some(data) = buffer.datas_mut().first_mut() else { continue };
                let (offset, size) = (data.chunk().offset() as usize, data.chunk().size() as usize);
                let Some(bytes) = data.data().and_then(|bytes| bytes.get(offset..offset + size)) else { continue };
                samples.clear();
                samples.extend(bytes.as_chunks::<4>().0.iter().map(|bytes| f32::from_le_bytes(*bytes)));
                heard(&samples);
            }
        })
        .register()?;
    let _stop = stop.attach(mainloop.loop_(), {
        let mainloop = mainloop.clone();
        move |()| mainloop.quit()
    });

    let mut info = AudioInfoRaw::new();
    info.set_format(AudioFormat::F32LE);
    info.set_rate(RATE);
    info.set_channels(1);
    let object = Object { type_: SpaTypes::ObjectParamFormat.as_raw(), id: ParamType::EnumFormat.as_raw(), properties: info.into() };
    let format =
        PodSerializer::serialize(std::io::Cursor::new(Vec::new()), &Value::Object(object)).expect("our own format is valid").0.into_inner();
    let mut params = [Pod::from_bytes(&format).expect("our own format is valid")];
    stream.connect(
        Direction::Input,
        None,
        pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS | pw::stream::StreamFlags::RT_PROCESS,
        &mut params,
    )?;
    mainloop.run();
    if let Some(why) = broken.take() {
        return Err(why.into());
    }
    Ok(stream.disconnect()?)
}

/// This long may pass until the first sound arrives.
pub const PATIENCE: Duration = Duration::from_secs(2);
