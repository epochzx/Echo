//! Which programs' sound makes up the PC's while more than one Discord is running.
//!
//! Windows gives everything but one program's sound, never everything but two. So with
//! more Discords than one the PC's sound is put together from the other programs instead,
//! each singled out. The programs are those in Windows' volume mixer, on every playback
//! device: one is listed from when it readies its sound, which is mostly well before it
//! plays any, and Windows tells of a new one as it comes.
//!
//! A program singled out brings the programs it started with it, so one that started
//! another heard here is heard for both, and one that started a Discord is left out.
//!
//! Windows' own sounds belong to no program in the mixer, and are not heard this way.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::Media::Audio::{
    AudioSessionStateExpired, DEVICE_STATE_ACTIVE, IAudioSessionControl, IAudioSessionControl2,
    IAudioSessionManager2, IAudioSessionNotification, IAudioSessionNotification_Impl, IMMDevice,
    IMMDeviceEnumerator, eRender,
};
use windows::Win32::System::Com::{CLSCTX_ALL, CoTaskMemFree};
use windows::core::{Interface, Ref, Result, implement};

use crate::foreground::{self, Listed};

/// Windows' shell, which starts nearly every program. It is never singled out: what it
/// started may hold a Discord whose own starter has gone, which no list shows.
const SHELL: &str = "explorer";

/// Windows' volume mixer, watched for programs that play sound.
pub struct Mixer {
    devices: Vec<Watched>,
    /// Set by Windows when a program readies a sound.
    changed: Arc<AtomicBool>,
    /// The programs seen in the mixer and still running. One that has let its sound go is
    /// kept, as it may ready another for every sound it plays.
    seen: Vec<u32>,
}

/// One playback device's part of the mixer.
struct Watched {
    id: String,
    sessions: IAudioSessionManager2,
    told: IAudioSessionNotification,
}

impl Drop for Watched {
    fn drop(&mut self) {
        let _ = unsafe { self.sessions.UnregisterSessionNotification(&self.told) };
    }
}

#[implement(IAudioSessionNotification)]
struct Told(Arc<AtomicBool>);

impl IAudioSessionNotification_Impl for Told_Impl {
    fn OnSessionCreated(&self, _: Ref<IAudioSessionControl>) -> Result<()> {
        self.0.store(true, Ordering::Release);
        Ok(())
    }
}

impl Mixer {
    pub fn new() -> Self {
        Self {
            devices: Vec::new(),
            changed: Arc::new(AtomicBool::new(false)),
            seen: Vec::new(),
        }
    }

    /// Whether a program has readied a sound since this was last asked.
    pub fn changed(&self) -> bool {
        self.changed.swap(false, Ordering::AcqRel)
    }

    /// The programs to single out, in order of id, for everything the PC plays but
    /// `discords`. `None` if no device's part of the mixer can be read. Nothing is opened:
    /// the mixer names the programs.
    pub fn programs(
        &mut self,
        devices: &IMMDeviceEnumerator,
        listed: &[Listed],
        discords: &[u32],
    ) -> Option<Vec<u32>> {
        let _ = unsafe { self.watch(devices) };
        // A device whose part cannot be read is let go of, and tried again the next time.
        self.devices
            .retain(|device| match unsafe { playing(&device.sessions) } {
                Ok(playing) => {
                    self.seen.extend(playing);
                    true
                }
                Err(_) => false,
            });
        if self.devices.is_empty() {
            return None;
        }
        self.seen.sort_unstable();
        self.seen.dedup();
        self.seen
            .retain(|program| listed.iter().any(|(id, _, _)| id == program));
        Some(apart(listed, &foreground::started(), discords, &self.seen))
    }

    /// Watches every playback device there now is, and lets go of those that have gone.
    unsafe fn watch(&mut self, devices: &IMMDeviceEnumerator) -> Result<()> {
        unsafe {
            let all = devices.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
            let mut ids = Vec::new();
            for n in 0..all.GetCount()? {
                let device = all.Item(n)?;
                let text = device.GetId()?;
                let id = text.to_string().unwrap_or_default();
                CoTaskMemFree(Some(text.0 as _));
                if !self.devices.iter().any(|watched| watched.id == id)
                    && let Ok(watched) = self.watched(&device, &id)
                {
                    self.devices.push(watched);
                }
                ids.push(id);
            }
            self.devices.retain(|watched| ids.contains(&watched.id));
        }
        Ok(())
    }

    unsafe fn watched(&self, device: &IMMDevice, id: &str) -> Result<Watched> {
        unsafe {
            let sessions: IAudioSessionManager2 = device.Activate(CLSCTX_ALL, None)?;
            let told: IAudioSessionNotification = Told(Arc::clone(&self.changed)).into();
            sessions.RegisterSessionNotification(&told)?;
            Ok(Watched {
                id: id.to_owned(),
                sessions,
                told,
            })
        }
    }
}

/// The programs with a sound ready on one device, playing this moment or not. ⚠️ Windows
/// tells of new ones only once it has been asked for this list.
unsafe fn playing(sessions: &IAudioSessionManager2) -> Result<Vec<u32>> {
    unsafe {
        let all = sessions.GetSessionEnumerator()?;
        let mut programs = Vec::new();
        for n in 0..all.GetCount()? {
            // One that goes while it is asked about is no reason to miss the rest.
            let Ok(session) = all.GetSession(n) else {
                continue;
            };
            if session.GetState() == Ok(AudioSessionStateExpired) {
                continue;
            }
            if let Ok(program) = session
                .cast::<IAudioSessionControl2>()
                .and_then(|session| session.GetProcessId())
                && program != 0
            {
                programs.push(program);
            }
        }
        Ok(programs)
    }
}

/// Of the programs `playing`, the ones to single out so that each is heard once and no
/// Discord is: none that a Discord started or that started one, and none started by
/// another that is singled out.
fn apart(
    listed: &[Listed],
    started: &HashMap<u32, i64>,
    discords: &[u32],
    playing: &[u32],
) -> Vec<u32> {
    let parents: HashMap<u32, u32> = listed
        .iter()
        .map(|(id, parent, _)| (*id, *parent))
        .collect();
    // The processes above this one, nearest first. Windows gives a process that has ended
    // its id away again, so a parent younger than its child is another program.
    let above = |process: u32| {
        let mut above = Vec::new();
        let mut child = process;
        while let Some(&parent) = parents.get(&child)
            && parents.contains_key(&parent)
            && parent != process
            && !above.contains(&parent)
            && started
                .get(&parent)
                .zip(started.get(&child))
                .is_none_or(|(parent, child)| parent <= child)
        {
            above.push(parent);
            child = parent;
        }
        above
    };
    let over_discord: Vec<u32> = discords.iter().flat_map(|id| above(*id)).collect();
    let programs: Vec<u32> = listed
        .iter()
        .filter(|(id, _, file)| {
            playing.contains(id)
                && !file.eq_ignore_ascii_case(SHELL)
                && !discords.contains(id)
                && !over_discord.contains(id)
                && !above(*id).iter().any(|id| discords.contains(id))
        })
        .map(|(id, _, _)| *id)
        .collect();
    let mut apart: Vec<u32> = programs
        .iter()
        .copied()
        .filter(|id| !above(*id).iter().any(|id| programs.contains(id)))
        .collect();
    apart.sort_unstable();
    apart
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The programs singled out of `playing` with Discord at 10 and Discord PTB at 20.
    fn singled_out(rows: &[(u32, u32, &str)], started: &[(u32, i64)], playing: &[u32]) -> Vec<u32> {
        let mut listed: Vec<Listed> = vec![
            (4, 1, "explorer".into()),
            (10, 999, "Discord".into()),
            (11, 10, "Discord".into()),
            (20, 4, "DiscordPTB".into()),
            (21, 20, "DiscordPTB".into()),
        ];
        listed.extend(
            rows.iter()
                .map(|(id, parent, file)| (*id, *parent, (*file).to_owned())),
        );
        let discords = foreground::discords(&listed);
        assert_eq!(discords, [10, 20]);
        apart(
            &listed,
            &started.iter().copied().collect(),
            &discords,
            playing,
        )
    }

    #[test]
    #[ignore = "readies a sound on the default playback device and plays nothing"]
    fn a_program_that_readies_a_sound_is_told_of() {
        use std::time::{Duration, Instant};
        use windows::Win32::Media::Audio::{
            AUDCLNT_SHAREMODE_SHARED, IAudioClient, MMDeviceEnumerator, eConsole,
        };
        use windows::Win32::System::Com::CoCreateInstance;

        crate::com::enter_apartment();
        let devices: IMMDeviceEnumerator =
            unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }.unwrap();
        let listed = foreground::listed();
        let mut mixer = Mixer::new();
        let before = mixer.programs(&devices, &listed, &[]).unwrap();
        mixer.changed();
        let client: IAudioClient = unsafe {
            let speakers = devices.GetDefaultAudioEndpoint(eRender, eConsole).unwrap();
            speakers.Activate(CLSCTX_ALL, None).unwrap()
        };
        let began = Instant::now();
        unsafe {
            let format = client.GetMixFormat().unwrap();
            client
                .Initialize(AUDCLNT_SHAREMODE_SHARED, 0, 1_000_000, 0, format, None)
                .unwrap();
            CoTaskMemFree(Some(format.cast()));
        }
        let ready = began.elapsed();
        while !mixer.changed() {
            assert!(began.elapsed() < Duration::from_secs(2), "never told");
            std::thread::sleep(Duration::from_millis(1));
        }
        let told = began.elapsed();
        let after = mixer.programs(&devices, &listed, &[]).unwrap();
        println!(
            "ready after {ready:?}, told after {told:?}, listed after {:?}",
            began.elapsed()
        );
        assert!(!before.contains(&std::process::id()));
        // Itself, or a program above it that is in the mixer too.
        assert!(mixer.seen.contains(&std::process::id()), "{after:?}");
    }

    #[test]
    fn every_program_but_the_discords_is_singled_out() {
        let rows = [(30, 4, "Game"), (40, 4, "browser"), (41, 40, "browser")];
        assert_eq!(singled_out(&rows, &[], &[11, 21, 30, 41]), [30, 41]);
        assert!(singled_out(&rows, &[], &[10, 11, 20, 21]).is_empty());
        assert!(singled_out(&rows, &[], &[]).is_empty());
    }

    #[test]
    fn a_program_started_by_another_is_heard_once() {
        let rows = [(30, 4, "launcher"), (31, 30, "helper"), (32, 31, "Game")];
        assert_eq!(singled_out(&rows, &[], &[30, 32]), [30]);
        assert_eq!(singled_out(&rows, &[], &[32]), [32]);
    }

    #[test]
    fn a_program_that_started_a_discord_is_left_out_but_not_what_else_it_started() {
        let rows = [
            (50, 4, "launcher"),
            (51, 50, "DiscordCanary"),
            (52, 50, "Game"),
        ];
        let listed: Vec<Listed> = rows
            .iter()
            .map(|(id, parent, file)| (*id, *parent, (*file).to_owned()))
            .collect();
        let found = apart(&listed, &HashMap::new(), &[51], &[50, 51, 52]);
        assert_eq!(found, [52]);
    }

    #[test]
    fn the_shell_and_what_a_discord_started_are_left_out() {
        let rows = [(30, 4, "Game"), (60, 11, "activity")];
        assert_eq!(singled_out(&rows, &[], &[4, 30, 60]), [30]);
    }

    #[test]
    fn an_id_given_to_a_younger_program_is_not_the_one_that_started_it() {
        // The game's starter has ended and the browser has its id now.
        let rows = [(40, 4, "browser"), (30, 40, "Game")];
        assert_eq!(singled_out(&rows, &[(40, 9), (30, 5)], &[30, 40]), [30, 40]);
        assert_eq!(singled_out(&rows, &[(40, 5), (30, 9)], &[30, 40]), [40]);
    }

    #[test]
    fn processes_said_to_have_started_each_other_are_no_trouble() {
        let rows = [(30, 31, "a"), (31, 30, "b"), (32, 32, "c")];
        assert_eq!(singled_out(&rows, &[], &[32]), [32]);
        assert!(singled_out(&rows, &[], &[30, 31]).len() <= 1);
    }
}
