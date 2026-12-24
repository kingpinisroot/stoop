//! Mikrofon über PipeWire. Der Strom lebt nur, solange jemand spricht oder Hands-free an ist.

use std::{
    thread::{self, JoinHandle},
    time::Duration,
};

use pipewire as pw;
use pw::spa::{
    param::{
        ParamType,
        audio::{AudioFormat, AudioInfoRaw},
    },
    pod::{Object, Pod, Value, serialize::PodSerializer},
    utils::{Direction, SpaTypes},
};

/// Alle Modelle erwarten 16 kHz mono.
pub const RATE: u32 = 16_000;

pub struct Mic {
    quit: pw::channel::Sender<()>,
    pub thread: Option<JoinHandle<()>>,
}

impl Mic {
    /// `heard` bekommt den Ton in kleinen Stücken, `failed` höchstens einmal den Grund für ein Ende.
    pub fn open(heard: impl FnMut(&[f32]) + 'static + Send, failed: impl FnOnce(String) + Send + 'static) -> Self {
        let (quit, stop) = pw::channel::channel();
        let run = move || {
            if let Err(e) = run(heard, stop) {
                failed(format!("The microphone is not available: {e}"));
            }
        };
        let thread = thread::Builder::new().name("microphone".into()).spawn(run);
        let thread = thread.inspect_err(|e| eprintln!("No thread for the microphone: {e}")).ok();
        Self { quit, thread }
    }
}

impl Drop for Mic {
    fn drop(&mut self) {
        let _ = self.quit.send(());
    }
}

fn run(mut heard: impl FnMut(&[f32]) + 'static, stop: pw::channel::Receiver<()>) -> Result<(), pw::Error> {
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
            // So zeigt GNOME an, wer das Mikrofon benutzt.
            *pw::keys::APP_NAME => "stoop",
            *pw::keys::NODE_LATENCY => "512/16000",
        },
    )?;
    let mut samples = Vec::new();
    // Der Listener muss vor dem Stream fallen (pipewire-rs #123), deshalb steht er darunter.
    let _listener = stream
        .add_local_listener::<()>()
        .state_changed({
            let mainloop = mainloop.clone();
            move |_, (), _, new| {
                if let pw::stream::StreamState::Error(e) = &new {
                    eprintln!("Microphone: {e}");
                    mainloop.quit();
                }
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
    stream.disconnect()
}

/// So lange darf es dauern, bis der erste Ton kommt.
pub const PATIENCE: Duration = Duration::from_secs(2);
