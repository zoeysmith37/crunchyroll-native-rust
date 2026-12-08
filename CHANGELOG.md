# Changelog

## 1.4.0 — 2026-12-08

### Added

- **Subtitle colour**: white, yellow, cyan, green or pink, in Settings → Playback and in the player.
- **A subtitle settings button in the player**, next to Subtitles, for size, timing and colour. These used to be
  tucked away at the bottom of the subtitles menu. Each one still previews live as you move through it.

### Changed

- The player's buttons no longer show their names underneath. They didn't fit and weren't needed.

### Fixed

- **Mark season as watched marks the right season.** Getting to it meant crossing the other season tabs, and each
  one opened as you went, so it marked the last season instead of yours. It now marks the season you started from,
  or the one you picked with OK on the way.
- **Subtitles come back straight after a seek.** They waited up to 3 seconds for the player to land exactly on the
  target, which is longer than most lines, so the line you landed in never showed. They now follow the picture from
  the moment it plays.

## 1.3.0 — 2026-12-08

### Added

- **The Magic Remote's pointer works.** Pointing at something focuses it and a click (or OK while the pointer
  shows) chooses it: cards, rows, tabs, the top bar and its menu, buttons, settings and their options, dropdowns, the
  search keyboard, the profile picker and editor, the avatar picker, dialogs. The wheel scrolls (a grid a row a
  notch). While the pointer is in use, lists hold still under it instead of sliding after the focus, and round arrows
  at a row's ends page along it. A click beside an open keyboard, list or menu closes it. In the player, moving the
  pointer brings the controls up, a click on the bar goes there, a click on the picture is play/pause, and the
  buttons, menus and skip button can be clicked. The arrows hide the pointer and everything is as before.
- **Subtitle size and timing in the player's subtitles menu**, under the languages: the subtitles change as the
  focus (or the pointer) moves through the choices, OK keeps it (and saves it to Settings), Back puts it back.

### Changed

- The player's menus scroll only as far as the focus needs, instead of keeping it on their bottom line.

## 1.2.0 — 2026-12-08

### Added

- **Automatic quality that follows the network.** With Video quality on Automatic, every quality up to 1080p is
  ready, and each segment comes from the best one the connection carries: measured as segments download, down at once
  when it slows, up a step at a time when it has held fast for two segments, starting from what the last video ended
  at. Qualities whose key the license didn't include, or whose segments don't line up, are left out. The fixed
  qualities stay fixed. (1.1.0 had called it "Best (up to 1080p)", which is all it used to be.)
- **Subtitle size** (small, normal, large, extra large) and **Subtitle timing** (up to a second earlier or later) in
  Settings → Playback, for drawn subtitles.


## 1.1.0 — 2026-12-08

### Added

- **Subtitles drawn by the app.** The player plays the clean picture and draws Crunchyroll's subtitle files (ASS and
  WebVTT) over it: dialogue at the bottom (above the controls while they show), signs at the top, white with a dark
  outline. Changing the language or turning them off is instant, with no black screen. Languages the font hasn't got
  (Arabic, Hindi, Tamil, Telugu, Thai, Chinese, Japanese, Korean) are still burned into the picture, as is a file
  that couldn't be read. Signs placed over the picture show at the top instead.

### Changed

- **Settings → Playback → Subtitles now does something**: "Drawn by the app" (the default, set once for everyone,
  since the setting was never read before) or "Burned into the video".
- Burned-in subtitles and quality changes play from the stream session already open instead of looking the video up
  and opening another: the picture is back sooner, and the account doesn't hold two streams meanwhile.
- **Video quality**: "4K (2160p)" is gone (it played at 1080p: Crunchyroll's streams stop there; a saved 4K is now
  1080p), and "Automatic" is called what it does, "Best (up to 1080p)".


## 1.0.9 — 2026-12-08

### Changed

- **Holding an arrow on the bar speeds up much faster**: the jump doubles every half second (5, 10, 20, 40, 80, 160,
  300 s), five jumps a second, so about 3 s of holding covers 10 minutes and a whole episode takes about 3.5 s. A
  jump is at most a tenth of the video; with the controls away, at most a minute. It used to step up every 2 s and
  stop at 30 s a jump (2 minutes of video a second) unless the stream had seek thumbnails. A tap is still 5 s.

### Fixed

- **The knob no longer jumps back for a moment after a seek**: until the player has taken a seek in it still reports
  where it was, and the bar showed that for a few frames. It now stays at the target until the picture's position
  comes near it. A new scrub straight after a seek also starts from the target instead of the old position.


## 1.0.8 — 2026-12-08

### Fixed

- **Crunchyroll's curated Home rows ("Found family", "Action packed") are in the interface's language.** They were
  always Spanish: sessions were signed in with a hard-coded `es-419`, and those titles come in the session's locale.
  Home now asks for them in the interface's language (and again when it changes), sessions start in it, and the
  catalog falls back to it when a profile names no content language.
- New profiles start with titles and subtitles in the interface's language instead of Spanish.


## 1.0.7 — 2026-12-08

### Fixed

- **The saved sign-in follows the one in use.** Crunchyroll hands back a new refresh token each time the session is
  renewed while the app runs, and only the one from launch was saved; it's now saved whenever it changes (checked
  every 15 s), so a long evening of watching doesn't end in the activation screen next time.
- **A video that stops while playing picks up where it was by itself** ("Reconnecting…"), up to three times (counted
  again after a minute of playing), instead of an error screen and OK. Stopping while paused (the TV taking the
  decoder under the screensaver) still waits for OK.

### Added

- **Settings → Account → Open my last profile**: at launch, straight to the profile chosen last instead of the
  picker (Back from Home still goes to the picker). Off unless turned on.

### Changed

- Faster to Home: the catalog takes the profile's content language from the profiles just fetched instead of asking
  for them again.


## 1.0.6 — 2026-12-08

The app's state machines, written down (`docs/state-machines.md`) and the reachable dead ends and races in them
fixed, each with a regression test. Numbers are that file's issues.

### Fixed

- **A failed profile save no longer freezes the app** (SM-1): the editor swallowed every key, Back included, because
  the failure never reached it.
- **Nothing is stuck after a failed request any more** (SM-1): the sign-in screen without a code (OK asks again), the
  start screen (it says so, tries again by itself, sooner with OK), home and music rows and feeds, season lists, and
  the Next button after a failed lookup all recover. A few failed checks of the sign-in code are waited out instead
  of quietly stopping.
- **A network or clock problem at launch no longer signs you out** (SM-2): only Crunchyroll refusing the saved token
  does; anything else keeps the session and tries again.
- **Answers only land where they were asked for** (SM-3): rows from another profile or the other row order stay out
  of Home; Back while a profile loads goes back to the profiles instead of quitting; the catalog only opens for the
  profile still being switched to; a sign-out can't be followed by the old account's profiles.
- **Leaving the player cancels what it was still opening** (SM-4), so no pipeline loads and no stream is held for
  nobody, and the next video doesn't wait on it; only the newest request for a video is answered (changing subtitles
  twice quickly could play the first choice); starting a video no longer blocks picture and catalog requests.

### Changed

- `serde_json`, `url` and `cookie` updated past their security advisories (SM-5).


## 1.0.5 — 2026-12-08

### Fixed

- **Video plays on newer TVs (webOS 23 and later).** Those TVs don't have `libwvcdm_shared.so`, the Widevine
  library the player was built on, so every episode failed with `dlopen libwvcdm_shared.so: cannot open shared
  object file`. They have `libwidevine-wrapper.so` instead: the same Chromium CDM interface 10 (the same entry points
  and classes) in front of LG's Widevine service. The player now uses whichever of the two the TV has, the old one
  first, and drives the wrapper the way Kodi and the webOS 25 DRM bridge do: hardware-secure codecs asked for, and the
  media pipeline told about the secure video path (`svpVersion` 40, `drm.type` `WIDEVINE_MODULAR`). webOS 5–22 TVs
  are driven exactly as before.
- **Each sample tells the CDM whether it's audio or video.** LG's `Decrypt` takes the stream type as a third
  argument (it's in the function's mangled name in both libraries), and it decides what comes back: video
  serialized for the secure video path, audio decrypted. It was never passed, so the CDM read whatever happened to be
  in the register.

### Changed

- Every call into the CDM runs on one thread of its own, as in Chromium (the wrapper keeps luna and socket state of
  its own between calls). Timers and the output protection answer come back as calls of their own on it.
- A Widevine library is probed before it's loaded for good, so one of the wrong kind (say a leftover symlink to
  `libwidevine_ce_cdm_shared.so`) is skipped instead of lending its symbols to the right one.
- When LG's wrapper isn't allowed to register on the luna bus under its own name
  (`com.webos.widevine-wrapper.…`), it's registered anonymously instead (`src/luna.rs` in the app).

### Added

- **`drm.json`** in the app's data folder overrides the library and the secure video path settings, to try things
  on a TV without rebuilding (see the README's "Newer TVs" section). The log says which library was loaded, its
  version and the settings in use.
- `tools/test-fake-cdm.sh`: the CDM host tested against a stand-in for LG's library on a computer (threads, callbacks,
  timers, promises, the stream type).

## 1.0.4 — 2026-11-16

### Fixed

- **The TV's decoders are given back when an episode ends.** The player stopped but stayed registered with the TV,
  holding a video and an audio decoder, so after one or two episodes the next one couldn't start until the app was
  restarted, and LG's screensaver came up over a playing episode. Now nothing is left once the player closes.
- **Seeking with held arrows no longer runs away.** A press jumps 5 seconds; held, an arrow jumps at most 4 times a
  second and further the longer it's held (10, 20, then 30 s; 60 and 90 on the bar with its thumbnails). Letting go
  starts over at 5 s.

### Changed

- The player's controls always come up on play/pause.
- OK with the controls hidden is play/pause.

## 1.0.3 — 2026-11-15

### Fixed

- **The next episode no longer gets stuck.** When the screensaver covered a paused video, webOS minimized the app
  and the TV refused it the video decoder ("Resource Allocation Error (601)"), so the next episode never started
  until the app was restarted. A start that fails is now tried again (twice, once the app is back in front), OK
  tries again after that, and a new video waits for the last one to give the decoder back.
- **OK on the seek bar no longer pauses.** It only confirms a move of the knob; play/pause is the button below it.
  Pausing there left the controls on screen for good.
- A pause the TV ignores is asked again, and the controls follow what the picture does.

### Changed

- **No spoilers while an episode loads:** a black screen with the series and episode number, no still and no
  episode name until the video plays.
- Up from the seek bar puts the controls away (it still goes to Skip intro / Next episode when they show).

### Added

- **Settings → Advanced → Detailed log:** timestamped lines for every request and how it ended, playback states,
  pauses, seeks and decoder hand-overs. `crunchy.log` keeps the two runs before it.

## 1.0.2 — 2026-11-11

- The interface follows the TV's language (English, Spanish, Portuguese, French, German, Italian), with a setting to
  pick another one.
- Skip intro / recap / credits comes up on its own as that part starts, for 5–30 seconds (a setting), then shows
  with the controls.
- Smaller player controls as an option; the times line up with the title.
- Framework7 Icons (MIT) replace Material Icons. The project is MIT-licensed and the IPK carries the license.

## 1.0.1 — 2026-11-11

- The episode behind the focused play button is looked up ahead: OK to first frame in 2.0 s.
- Less work at rest: 1.2 % of one CPU core while nothing moves.

## 1.0.0 — 2026-11-11

- First release: home, series and movie pages, Simulcast, Series, Movies, Music, My List and Search; the player
  with seek thumbnails, skip buttons, next episode and audio, subtitle and quality menus; device-code sign-in and
  profiles.
