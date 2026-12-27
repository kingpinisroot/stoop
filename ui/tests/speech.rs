//! How the program finds Piper, its voices, a player and `spd-say`. That depends on the environment, so every case runs
//! in a process of its own. All programs here are scripts that make no sound.

use std::{
    env, fs,
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Command, id},
};

use stoop_ui::{
    settings::Settings,
    voice::{
        piper::VOICES,
        speak::{Speaker, Speech},
    },
};

const CHILD: &str = "STOOP_TEST_SPEAKS";

fn script(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, format!("#!/bin/sh\n{text}\n")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

/// Runs in the child, with nothing but the environment of its case.
#[test]
fn speaks() {
    if env::var_os(CHILD).is_none() {
        return;
    }
    let (speaker, settings, text) = (Speaker::find(), Settings::default(), "The calculator is open.");
    assert!(speaker.can_speak(&settings));
    let plan = speaker.plan(&settings, text);
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    assert_eq!(runtime.block_on(speaker.say(Speech::default(), text.into(), plan)), None);
}

#[test]
fn the_environment_decides_who_speaks() {
    let folder = env::temp_dir().join(format!("stoop-speech-{}", id()));
    let bin = folder.join("bin");
    let piper = |name: &str| format!("cat > /dev/null; printf {name}");
    script(&bin.join("spd-say"), &format!("printf system > {}/heard", folder.display()));
    script(&bin.join("pw-play"), &format!("cat > {}/heard", folder.display()));
    script(&folder.join("player"), &format!("printf 'player:' > {0}/heard; cat >> {0}/heard", folder.display()));
    script(&folder.join("named"), &piper("named"));
    script(&folder.join("models/piper/piper"), &piper("downloaded"));
    script(&folder.join("share/stoop/piper/piper"), &piper("shared"));
    // The configuration tool for gaming mice has the same name.
    script(&folder.join("mouse/piper"), "# from gi.repository import Gtk\nprintf mouse");
    // One that does not say so, and neither may open its window.
    let wrapper = "[ -z \"$DISPLAY$WAYLAND_DISPLAY$WAYLAND_SOCKET$XDG_RUNTIME_DIR$DBUS_SESSION_BUS_ADDRESS\" ] || echo > \"$0.window\"
        echo \"$*\" >> \"$0.args\"; echo 'Usage: piper [--version]'";
    script(&folder.join("wrapper/piper"), wrapper);
    let speaking = format!("if [ \"$1\" = --help ]; then echo '--model --config --output_raw'; exit; fi; {}", piper("speaking"));
    script(&folder.join("speaking/piper"), &speaking);
    script(&folder.join("own/piper"), &piper("own"));
    script(&folder.join("own/piper-tts"), &piper("own-tts"));
    for models in ["models", "share/stoop/models"] {
        fs::create_dir_all(folder.join(models)).unwrap();
        for voice in &VOICES {
            for end in ["onnx", "onnx.json"] {
                fs::write(folder.join(models).join(format!("{}.{end}", voice.id)), "{}").unwrap();
            }
        }
    }
    let at = |name: &str| folder.join(name).display().to_string();
    let path = |more: &[&str]| more.iter().map(|name| at(name) + ":").collect::<String>() + &at("bin") + ":/usr/bin:/bin";
    let cases = [
        (vec![("STOOP_PIPER_BIN", at("named")), ("STOOP_MODELS", at("models")), ("PATH", path(&["own"]))], "named"),
        (
            vec![
                ("STOOP_PIPER_BIN", at("named")),
                ("STOOP_AUDIO_PLAYER", at("player")),
                ("STOOP_MODELS", at("models")),
                ("PATH", path(&[])),
            ],
            "player:named",
        ),
        (vec![("STOOP_MODELS", at("models")), ("PATH", path(&["own"]))], "own-tts"),
        (vec![("STOOP_MODELS", at("models")), ("PATH", path(&["mouse"]))], "downloaded"),
        (vec![("XDG_DATA_HOME", at("share")), ("PATH", path(&["mouse"]))], "shared"),
        (vec![("STOOP_MODELS", at("models")), ("PATH", path(&["wrapper"]))], "downloaded"),
        (vec![("STOOP_MODELS", at("models")), ("PATH", path(&["speaking"]))], "speaking"),
        // Whoever names a program knows what it is. Nobody asks this one.
        (vec![("STOOP_PIPER_BIN", at("named")), ("STOOP_MODELS", at("models")), ("PATH", path(&["wrapper"]))], "named"),
        // Nothing of Piper is there.
        (vec![("STOOP_MODELS", at("empty")), ("PATH", path(&["mouse"]))], "system"),
        // What does not exist does not get in the way.
        (vec![("STOOP_PIPER_BIN", at("gone")), ("STOOP_MODELS", at("models")), ("PATH", path(&["own"]))], "downloaded"),
    ];
    for (variables, heard) in cases {
        let mut child = Command::new(env::current_exe().unwrap());
        child.args(["--exact", "speaks", "--nocapture"]).env_clear().env("HOME", at("home")).env(CHILD, "1");
        for name in ["DISPLAY", "WAYLAND_DISPLAY", "WAYLAND_SOCKET", "XDG_RUNTIME_DIR", "DBUS_SESSION_BUS_ADDRESS"] {
            child.env(name, "/dev/null/stoop");
        }
        let output = child.envs(variables.clone()).output().unwrap();
        assert!(output.status.success(), "{variables:?}\n{}", String::from_utf8_lossy(&output.stderr));
        assert_eq!(fs::read_to_string(folder.join("heard")).unwrap(), heard, "{variables:?}");
        fs::remove_file(folder.join("heard")).unwrap();
    }
    // It was asked once, by the only case that has nothing better to go by.
    assert_eq!(fs::read_to_string(folder.join("wrapper/piper.args")).unwrap(), "--help\n");
    assert!(!folder.join("wrapper/piper.window").exists());
    fs::remove_dir_all(&folder).unwrap();
}
