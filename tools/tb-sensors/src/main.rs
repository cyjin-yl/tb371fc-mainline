// SPDX-License-Identifier: AGPL-3.0-only
//! tb-sensors: what the TB371FC needs on top of iio-sensor-proxy (docs/sensors.md).
//!
//! The hall sensor under the cover belongs to the sensor DSP, as on stock. `lid` turns its
//! reports into a normal Linux lid switch, `screen` does what stock does with the cover.

mod dbus;
mod hub;
mod ssc;
mod sys;

use dbus::{Bus, Target};
use hub::{Hub, News};
use std::io;
use std::os::unix::fs::MetadataExt;
use std::process::{Command, ExitCode};
use std::time::{Duration, Instant};

const USAGE: &str = "\
tb-sensors lid [--print] [--closed near|far]   cover hall sensor -> SW_LID (root); --print only shows it
tb-sensors screen                              user session: screen off and on with the cover
tb-sensors wait SECONDS TYPE...                until the sensor hub has these sensors";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match args[..] {
        ["lid", ref options @ ..] => match lid_options(options) {
            Some((print, near_is_closed)) => lid(print, near_is_closed),
            None => return usage(),
        },
        ["screen"] => screen(),
        ["wait", seconds, ref types @ ..] if !types.is_empty() => match seconds.parse() {
            Ok(s) => wait(Duration::from_secs(s), types),
            Err(_) => return usage(),
        },
        _ => return usage(),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("tb-sensors: {e}");
            ExitCode::FAILURE
        }
    }
}

fn usage() -> ExitCode {
    eprintln!("{USAGE}");
    ExitCode::from(2)
}

fn lid_options(mut options: &[&str]) -> Option<(bool, bool)> {
    let (mut print, mut near_is_closed) = (false, true);
    loop {
        options = match options {
            [] => return Some((print, near_is_closed)),
            ["--print", rest @ ..] => {
                print = true;
                rest
            }
            ["--closed", side @ ("near" | "far"), rest @ ..] => {
                near_is_closed = *side == "near";
                rest
            }
            _ => return None,
        }
    }
}

fn lid(print: bool, near_is_closed: bool) -> io::Result<()> {
    let mut hub = Hub::new(&["hall"])?;
    // Created with the first real state, so that there is no lid without a working sensor.
    let mut switch: Option<sys::LidSwitch> = None;
    loop {
        match hub.next(None)? {
            News::Found(id) => {
                eprintln!("hall sensor found");
                hub.enable(id)?;
            }
            News::Hall { near, status } => {
                let closed = near == near_is_closed;
                if print {
                    let (field, cover) =
                        (if near { "near" } else { "far" }, if closed { "closed" } else { "open" });
                    println!("magnet {field}, status {status}: cover {cover}");
                } else if status != 0 {
                    if switch.is_none() {
                        switch = Some(sys::LidSwitch::new()?);
                    }
                    switch.as_mut().unwrap().set(closed)?;
                }
            }
            News::Lost => {
                eprintln!("sensor DSP stopped; the cover counts as open");
                if let Some(s) = &mut switch {
                    s.set(false)?;
                }
            }
            News::Deadline => {}
        }
    }
}

fn wait(limit: Duration, types: &[&str]) -> io::Result<()> {
    let mut hub = Hub::new(types)?;
    let deadline = Some(Instant::now() + limit);
    while !hub.missing().is_empty() {
        if let News::Deadline = hub.next(deadline)? {
            let text = format!("not on the sensor hub: {}", hub.missing().join(" "));
            return Err(io::Error::new(io::ErrorKind::TimedOut, text));
        }
    }
    Ok(())
}

const LOGIND: Target = Target { name: "org.freedesktop.login1", path: "/org/freedesktop/login1" };
const LOGIND_IFACE: &str = "org.freedesktop.login1.Manager";
const DISPLAY: Target =
    Target { name: "org.gnome.Mutter.DisplayConfig", path: "/org/gnome/Mutter/DisplayConfig" };
const SCREENSAVER: Target = Target { name: "org.gnome.ScreenSaver", path: "/org/gnome/ScreenSaver" };
const POWER_ON: i32 = 0;
const POWER_OFF: i32 = 3;

/// Acts on changes only: starting with a closed cover leaves the screen alone.
fn screen() -> io::Result<()> {
    let uid = std::fs::metadata("/proc/self")?.uid();
    let session_bus = std::env::var("XDG_RUNTIME_DIR").map_err(io::Error::other)? + "/bus";
    let mut system = Bus::connect("/run/dbus/system_bus_socket", uid)?;
    system.subscribe(
        "type='signal',sender='org.freedesktop.login1',path='/org/freedesktop/login1',\
         interface='org.freedesktop.DBus.Properties',member='PropertiesChanged'",
    )?;
    let mut closed = system.get_bool(&LOGIND, LOGIND_IFACE, "LidClosed")?;
    loop {
        system.wait_signal()?;
        let now = system.get_bool(&LOGIND, LOGIND_IFACE, "LidClosed")?;
        if now == closed {
            continue;
        }
        closed = now;
        // Connected per change: an idle connection would collect the session's broadcasts.
        if let Err(e) = Bus::connect(&session_bus, uid).and_then(|mut s| cover(&mut s, closed)) {
            eprintln!("cover {}: {e}", if closed { "closed" } else { "opened" });
        }
    }
}

fn cover(session: &mut Bus, closed: bool) -> io::Result<()> {
    if closed && lock_enabled() {
        // First, so that the lock screen is what shows when the cover opens. The shell answers
        // once it is up; Bus gives up after a while, and the screen goes off anyway.
        if let Err(e) = session.call(&SCREENSAVER, SCREENSAVER.name, "Lock", "", &[]) {
            eprintln!("lock: {e}");
        }
    }
    let mode = if closed { POWER_OFF } else { POWER_ON };
    session.set_int(&DISPLAY, DISPLAY.name, "PowerSaveMode", mode)
}

fn lock_enabled() -> bool {
    Command::new("gsettings")
        .args(["get", "org.gnome.desktop.screensaver", "lock-enabled"])
        .output()
        .is_ok_and(|o| o.stdout.starts_with(b"true"))
}
