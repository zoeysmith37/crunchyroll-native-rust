# State machines

Every place the app keeps state that moves between named situations, explicit (an `enum`) or implicit (a set of
`Option`s and flags that together act as one), with its invariants and transitions. The last part lists the invalid
states and transitions the code could actually reach, the evidence, and what changed. **Keep this file in step with
the code:** a change to a transition here is a change to the table.

How the pieces talk: the UI thread runs `CrunchyApp::frame` (screens, pages, keys) and sends `Command`s to the worker;
the worker (`app/worker.rs`) runs **each command as its own Tokio task, concurrently**, and answers with `Event`s that
the UI drains once a frame. So answers can arrive in any order and long after the screen that asked has gone. Every
machine below that waits on an answer has to say which answers it takes.

Notation: `A —event/key→ B` with *[guard]* and *(effect)*.

---

## 1. App screens (`app/mod.rs`, `Screen`)

States

| State | Meaning |
|---|---|
| `Starting { failed, failures, retry_at }` | launch, or after signing out: the saved session is being checked |
| `Switching(id)` | profile `id` was chosen; skeleton until the session is that profile |
| `SignIn { code, expired, failed }` | showing (or waiting for) a device code |
| `Profiles(screen)` | the profile picker |
| `Main { bar, in_bar, pages }` | the catalog: top bar, one page per tab |

Over any screen: `stack` (pages pushed on top, the last one shown and keyed) and `alert` (a dialog that takes every
key while it's up).

Invariants
- **I1** Exactly one request is behind `Starting` or `SignIn` at a time; whenever none is (it failed), the screen
  says so and offers OK (and `Starting` also retries by itself).
- **I2** `Main` only opens from `Switching(id)` on `ProfileReady(id)` for that same `id`; `state.account.current`
  is that `id`.
- **I3** Back quits only from `Starting` and `SignIn`; everywhere else it goes back.
- **I4** `stack` is empty on `Starting`, `SignIn` and `Profiles` (they clear it).

Transitions

| From | Event / key | Guard | To | Effect |
|---|---|---|---|---|
| (launch) | — | | `Starting` | `Start` |
| `Starting` | `NeedsSignIn` | | `SignIn` | `RequestCode` |
| `Starting` | `Profiles` | | `Profiles` | |
| `Starting` | `Profiles` | "Open my last profile" on, last profile listed | `Switching(last)` | `SelectProfile(last)` (launch only) |
| `Starting` | `StartFailed(msg)` | | `Starting{failed: msg, failures+1}` | retry after 3 s, doubling to 60 s |
| `Starting` | frame | `retry_at` passed | `Starting` | `Start` |
| `Starting` | OK | `failed` | `Starting` | `Start` now |
| `Starting` | Back | | quit | |
| `SignIn` | `Code(c)` | | `SignIn{code: c}` | |
| `SignIn` | `CodeExpired` | | `SignIn{expired}` | |
| `SignIn` | `CodeFailed(msg)` | | `SignIn{failed: msg}` | |
| `SignIn` | OK | `expired` or `failed` | `SignIn{}` | `RequestCode` |
| `SignIn` | `Profiles` | | `Profiles` | (the code was entered) |
| `SignIn` | Back | | quit | |
| `Profiles` | select `id` | | `Switching(id)` | `SelectProfile(id)`, saved as last profile |
| `Switching(id)` | `ProfileReady(id)` | same `id` | `Main` | Home shown |
| `Switching(id)` | `ProfileReady(other)` | | `Switching(id)` | dropped (stale) |
| `Switching(id)` | `ProfileFailed(id)` | | `Profiles` | (toast from the worker) |
| `Switching(id)` | Back | | `Profiles` | a late `ProfileReady(id)` is then dropped |
| `Main` | Back on Home | | `Profiles` | `Profiles` |
| any | `NeedsSignIn` | | `SignIn` | stack cleared, `RequestCode` |
| any | sign out (alert) | | `Starting` | stack cleared, `SignOut` |
| `Main` | `ContentLanguage` | | `Main` (fresh pages) | the tab kept |

`Main` inside: `in_bar` flips on `Nav::Bar` (Up from a page) and `BarNav::Down`; `take_focus` moves focus down once a
page's first content arrives; the bar's `Show(tab)` creates a tab's page on first use (`show_tab`).

## 2. Sign-in (`worker.rs::sign_in`, `core/auth.rs`)

Per `RequestCode`: up to `CODE_RENEWALS` (6) codes of 5 minutes each; per code, poll every `interval`.

| State | Event | To |
|---|---|---|
| asking for a code | answer | polling (`Code` sent) |
| asking for a code | error | **ended** (`CodeFailed`) |
| polling | `Pending` (empty answer, any 4xx) | polling |
| polling | `Expired` (410 or "expired") | next code, or **ended** (`CodeExpired`) after 6 |
| polling | `Authorized(token)` | session made (`set_session`), `Profiles` sent |
| polling | error | polling, while fewer than `POLL_FAILURES` (5) in a row; then **ended** (`CodeFailed`) |

Invariant **I5**: while a code is on screen, something is polling for it; when polling stops for good, the screen
shows `CodeExpired` or `CodeFailed`.

## 3. Session (`worker.rs` `Shared.session`, `core/session.rs`)

`None` → `Some(session)` on a restored or new sign-in; `Some` → `None` on sign out. `set_session` bumps
`session_gen` on every change.

`Session::restore` outcome:

| Login error | Means | Result |
|---|---|---|
| none | | `Some(session)`, rotated token saved |
| `client_inactive` / `invalid_client` | app credentials rotated | `Err` → `start` refetches them once and retries |
| `refused()`: `Authentication`, HTTP 400/401/403 | the token was refused | `None` → sign in again |
| anything else (no network, TLS, timeout, 5xx, 429, Cloudflare, decode) | nothing about the token | `Err` → `StartFailed`, session kept on disk |

While a session is up, crunchyroll-rs renews the access token by itself, which hands back a new refresh token; a
task in the worker checks every 15 s (`TOKEN_CHECK`) and saves it when it changed (`save_rotated_token`; never an
empty or missing one over a saved one).

The profiles fetched last are kept with the `session_gen` they're of; the catalog's context takes the content
language from them instead of fetching them again on the way to Home. Any profile change (update, create, delete)
drops them first.

Invariants
- **I6** Only a refusal sends a saved session to the sign-in screen.
- **I6b** The refresh token on disk is the session's current one, give or take 15 s.
- **I7** An answer about the account is only sent if the session it was asked of is still current (`send_profiles`
  compares `session_gen` before and after).

## 4. Feeds: Home and Music (`home.rs`, `music.rs`, `feed.rs`)

Page: `requested`, `key`, `failures`, `retry_at`, `feed`.

| State | Event | Guard | To |
|---|---|---|---|
| not asked | shown | | loading `key = next_key()` (`LoadHome{key}` / `MusicFeed{key}`) |
| loading `k` | `Home{k}` / `MusicFeed{k}` | same `k` | rows (all unrequested) |
| loading `k` | `HomeFailed(k)` / `MusicFeedFailed(k)` | same `k` | failed, retry at 3 s · 2ⁿ (≤ 60 s) |
| failed | frame | due | loading new `k` |
| any | answer with another key | | unchanged (dropped) |
| rows | Home shown with the other "continue watching first" order | | loading new `k` |
| rows | interface language changed (Home only) | | loading new `k` |

Home asks in the interface's locale (`LoadHome{locale}`, crunchyroll-rs `home_feed_in`): Crunchyroll's curated
row titles ("Found family") come in it, beside the rows the app titles itself. Sessions are signed in with the
interface's locale too (it was always `es-419`, so those titles were Spanish whatever the interface was).

Row (`FeedRow`): `cards`, `requested`, `failures`, `retry_at`.

| State | Event | To |
|---|---|---|
| unrequested | near the row in view (`wanted`) | requested (`LoadRow{key}` / `MusicRow{key}`) |
| requested | `Row{key, i}` | loaded |
| requested | `RowFailed{key, i}` | failed: unrequested, `retry_at` = 3 s · 2ⁿ |
| failed | near the row in view and due | requested |
| loaded | `RowFailed` (late) | loaded (ignored) |
| loaded | Home: something was watched | requested again ("continue watching" only) |

Invariants: **I8** a row is filled only by the load that made it (same `key`); **I9** no row or feed stays a
skeleton for good after a failure while it's on screen.

## 5. Show page lists (`show.rs`)

`requested: HashSet<id>`, `episodes: Map<id, list>`, `list_retry: Option<(id, failures, at)>`, `marking`, `failed`.

| State of list `id` | Event | To |
|---|---|---|
| not asked | season shown | asked (`Episodes(id)`) |
| asked | `Episodes(id)` | loaded |
| asked, never loaded | `EpisodesFailed(id)` | not asked, retry at 3 s · 2ⁿ (if still the list shown) |
| loaded | `EpisodesFailed(id)` (marking failed) | loaded, `marking` off |
| loaded, marking | `Episodes(id)` / `MarkedWatched` | loaded, `marking` off |

The show itself: `Show(id)` → shown, `ShowFailed(id)` → `failed` (the page shows it; reopening asks again). Grids
(`grid.rs`) key every page request (`Grid{key}` / `GridFailed(key)`).

## 6. Profile editor (`profile_edit.rs`)

| State | Event / key | To |
|---|---|---|
| editing | Save with changes | saving (`UpdateProfile` / `CreateProfile`) |
| editing | Save, nothing changed | closed |
| saving | `ProfileSaved` | done (closed) |
| saving | `ProfileSaveFailed` | editing (the toast says why) |
| saving | Back | closed (the profiles reload either way) |
| saving | any other key | saving |

Invariant **I10**: every save ends in `ProfileSaved` or `ProfileSaveFailed`, and Back always works.

## 7. Player page (`app/player.rs`)

Implicit state from `requested`/`request`, `playback`, `started`, `failed`, `stopped_at`, `retry_at`, `retries`,
`ended_at`, `adjacent`, `next`, `done`:

| State | Defined by |
|---|---|
| **Opening** | `request ≠ 0`, `playback = None`, `failed = None`, `retry_at = None` |
| **Waiting to retry** | `retry_at = Some` |
| **Couldn't start** | `failed = Some`, `stopped_at = None` |
| **Buffering** | `playback = Some`, `!started` |
| **Playing / Paused** | `started`, `failed = None`, engine state |
| **Stopped** | `failed = Some`, `stopped_at = Some` (it played, then the pipeline failed) |
| **Ended** | `ended_at = Some` |
| **Done** | `done` (the app pops the page) |

| From | Event / key | Guard | To | Effect |
|---|---|---|---|---|
| (new) | shown | | Opening | `Play{id, request}` |
| Opening | `Playback(id, r)` | `r == request` | Buffering | `SkipEvents`, next episode looked up |
| Opening | `PlaybackFailed(id, r)` | `r == request`, retries < 2 | Waiting to retry | |
| Opening | `PlaybackFailed(id, r)` | `r == request`, retries = 2 | Couldn't start | |
| Opening | answer with another `r` | | Opening | dropped |
| Waiting to retry | frame, due, in front | | Opening | new `request` |
| Couldn't start | OK | | Opening | `retries = 0` |
| Buffering | engine `Playing` | | Playing | `ever_played` |
| Buffering | engine `Failed` | | as `PlaybackFailed` | |
| Playing | engine `Failed` | was playing, fewer than 3 resumes | Waiting to retry (from where it stopped) | playhead saved, "Reconnecting…" |
| Playing | engine `Failed` | paused, or 3 resumes | Stopped | playhead saved |
| Playing | a minute of playing | | Playing | resumes forgotten |
| Stopped | OK / Play | | Opening (from where it stopped) | |
| Playing | engine `Ended` | | Ended | playhead saved |
| Ended | 2 s later (`NEXT_AFTER`) | episode | asks `Adjacent(forward)` | |
| any | `Adjacent{card: Some}` | asked for | Opening (the other episode) | |
| any | `Adjacent{card: None}` | asked for, Ended | Done | |
| any | `Adjacent{failed}` | asked for | Ended → Done; else a toast | `adjacent` cleared |
| any | Back | | (page closed) | playhead saved, `StopPlay{request}` |
| any | menu change (audio/subtitles/quality) | | Opening (same position) | new `request` |

Subtitles (`wanted.subtitles`, `wanted.drawn` from Settings, `drawn_sub`, `subs`, `held_stream`): what a language
becomes is `player::plan` — off or the audio's own language: none; drawn by the app when Settings say so and the font
has it (Latin, Greek, Cyrillic); else burned in when the stream has it that way; else drawn anyway.

| From | Choice / event | To | Effect |
|---|---|---|---|
| clean picture, drawn `a` or none | drawn `b` or off | clean picture, drawn `b` or none | at once: `Subtitles{url}` if not read yet (`subs` dropped) |
| any | a burned-in language, or anything from burned-in | Opening (same position) | `held_stream` kept: the worker plays from the open stream session |
| drawn `a` | `Subtitles(url)` | lines shown | only for the file wanted now |
| drawn `a` | `SubtitlesFailed(url)` | burned-in `a` (reopen) if the stream has it, else none and a toast | |
| Opening | `Playback` | its `tracks.drawn` shown | `held_stream` dropped (the new playback holds the session) |

After a seek, lines follow the player's position as soon as it's within 10 s before the target (the keyframe the picture starts on) rather than waiting out the bar's hold. Lines show at the position the player last reported run on while playing (it reports 4 times a second), at most
0.5 s past it; none while scrubbing or a seek is being taken in.

Seeking: `jump` (the knob moved, not yet sent) → after 700 ms of rest, or OK on the bar → `seeking(target)` (sent) →
cleared once the player reports a position within 3 s of the target, or after 3 s. The bar shows `jump`, else the
`seeking` target, else the player's position (**I14**: the knob never shows the position from before a seek that was
sent). Holding an arrow doubles the jump every 0.5 s from 5 s, up to 300 s and a tenth of the video (60 s with the
bar out of view); a new press starts at 5 s.

Size, timing and colour (`subtitle_scale`, `subtitle_delay_ms`, `subtitle_colour`, from Settings when the page is
shown): the subtitle settings button (drawn subtitles only) opens a menu of the three, each opening its own menu over
the same button. Moving their focus (keys or pointer) shows
that choice at once (a preview, not saved); OK saves it to Settings and goes back to the subtitle settings menu; Back goes
back without it; a click beside the menu, Left or Right close it without it (**I15**: what's drawn always ends up
what Settings say, unless a size, timing or colour menu is open).

Invariants: **I10b** a video that stops while playing is picked up again by itself a few times before it asks for
OK, and never starts playing by itself after stopping while paused; **I11** only the newest request's answer is taken; **I12** leaving cancels whatever is still being
opened; **I13** an `Adjacent` request is always answered, so `adjacent` never stays set.

## 8. Play requests in the worker (`worker.rs`, `PlayRequests`)

`newest` (highest request asked), `stopped` (highest request stopped), `opening: (request, task)`.

- The stream session of the playback opened last is kept as a `Weak`: while the page still holds it (a reopen of
  the same version), `open` plays from it instead of a new session; if that fails, once more with a new one.
- `want(r)`: `newest = max(newest, r)`. `stop(r)`: `stopped = max(stopped, r)`; the task opening a request ≤ `r` is
  aborted.
- `r` is current iff `newest == r && stopped < r`.
- `opening(r, task)`: if `r` isn't current, or a newer request is opening, `task` is aborted; else it replaces (and
  aborts) the older one.
- An opened `Playback` whose request isn't current is dropped in the worker, which unloads its pipeline and releases
  its stream.

Request keys only grow (`next_key`), so this holds whatever order the commands' tasks run in.

## 9. Engine (`player/src/engine.rs`)

`State`: `Loading → Playing ⇄ Paused`, `Playing/Paused → Loading` (seek), `→ Ended` (end of stream), `→ Failed(why)`
(pipeline error event, a segment that can't be had, or the position standing still for 20 s while it should play). `Ended` and `Failed` are final for that
`Player`.

Automatic quality (`Abr`): every quality up to the cap whose key came with the license and whose segments line up
(`aligned`) is a rendition to choose from, lowest bitrate first. Each segment comes from `Abr::current()`; its
video's download time updates the throughput estimate (a slower sample is believed at once, a faster one moves it by a
fifth), and the choice follows: down at once to the best rendition within 70 % of the estimate, up one step once that
has allowed it for two segments in a row. It starts from the estimate the last video ended with, else at about 720p.
A segment carries its own rendition's parameter sets on its keyframe, so the decoder follows a switch; the load
payload names the largest picture. A fixed quality is one rendition, and never switches.

The decoder: `LOADED` counts pipelines loaded. `take_decoder` waits (≤ 5 s) for 0 and counts one in;
`give_decoder_back` when the feeder thread ends (after `Unload`). `Player::start` now runs on a blocking thread, so
that wait never holds one of the worker's two Tokio threads.

## 10. CDM (`player/src/cdm.rs`)

`module` (once per process): candidates tried in order → loaded (`Legacy` | `Wrapper`) or error.
Instance: created (`CreateCdmInstance`) → initialized (`OnInitialized(true)`, 30 s) → server certificate → session
(`license_request`: promise + message) → keys (`update`) → decrypting → closed + destroyed (on drop). Every call runs on
the instance's own thread; callbacks may come from any thread and only queue events or calls.

## 11. Pictures (`app/images.rs`)

`Pending{tries} → Ready` on `Image`; `Pending → Failed{at, tries}` on `ImageFailed`; `Failed → Pending` when asked
again after 2 s · 2^tries, up to 3 tries; `Ready → (evicted)` over the memory budget.

## 12. The pointer (`app/pointer.rs`, `CrunchyApp::handle_input`)

State: `hits.at` (where the pointer is, `None` while hidden), `drawn` (what the last frame could be clicked on: its
rectangle, who drew it, a `Spot` in their terms, and what a click does), `hovered` (the spot last focused), `led`
(the pointer moved the focus last), `pressed` (the last OK and whether it was a click).

| From | Input | Guard | To | Effect |
|---|---|---|---|---|
| hidden | `Move(x, y)` | | showing | the page's `moved` (the player brings its controls up); hover as below |
| showing | `Move` onto a spot | not the one hovered, a focusable one, only a dialog's while one is open | showing, `led` | its owner's `hover(spot)`: the focus goes there (onto the bar, `in_bar`; onto the page, off it) |
| showing | `Click` on a spot | not within 250 ms of a key OK | showing, not `led` | hover, then the page's `click` or else OK; an arrow: the focus goes to the row's spot and the row slides to it |
| showing | `Click` on nothing | Starting / Sign-in screen | | OK (try again) |
| showing | key OK | over a spot, not within 250 ms of a click | | as a click there |
| any | key OK | otherwise | | OK |
| showing | an arrow key | | hidden, not `led` | the key, as ever |
| any | `Wheel(n)` | | not `led` | per notch, the page's `wheel` (a grid: a row) or else Down/Up |
| showing | `Leave` (off the window, or webOS hid the cursor) | | hidden | |

Invariants: **P1** while `led`, no list scrolls to follow the focus (`pointer::follow`), so what's under a still pointer
doesn't move and focus it something else; any key, the wheel or a click ends it. **P2** OK after the arrows is never a
click where the pointer was (the arrows hide it). **P3** one press is one OK, even when webOS sends both the button and
the key. **P4** under a dialog only the dialog's buttons answer the pointer. **P5** an open keyboard, list or menu takes
the pointer as it takes the keys: hovering elsewhere does nothing, and a click elsewhere closes it (Back). **P6**
what a clip hides can't be clicked.

---

## Invalid states and transitions found, and fixed

Grouped as issues, by impact (SM-1 is the worst); each is a GitHub issue on the fork (#2–#6). Each item names the code that made it reachable.

### SM-1 (#2) — Stuck after a failed request, with no way out but quitting (high)

1. **The profile editor swallowed every key, Back included, after a failed save.** `ProfileEdit::key` returned `Stay`
   while `saving`; the only way out of `saving` was `Event::Error(_) => self.saving = false`, but
   `CrunchyApp::handle_event` toasts `Event::Error` and never routes it to pages, so that arm was dead code.
   *Reached by:* a username taken, any network error while saving. *Fix:* `ProfileSaveFailed`, sent by the worker on
   either failure and routed to pages; Back always leaves. *Test:* `profile_edit::a_save_that_failed_gives_the_form_back`.
2. **The sign-in screen with no code and nothing on its way.** `RequestCode` failing left `SignIn{code: None,
   expired: false}`, and OK only acted when `expired`. *Reached by:* the TV's clock being wrong (seen on 8 December
   2026: `certificate not valid yet`), no network. *Fix:* `CodeFailed` → the screen says so; OK asks again. *Test:*
   `app::a_sign_in_code_that_couldnt_be_had_is_asked_for_again_with_ok`.
3. **The start skeleton for good.** `Start` failing only toasted; `Starting` had no retry and Back quit. *Fix:*
   `StartFailed` → message, automatic retry with backoff, OK retries now. *Test:*
   `app::a_failed_start_goes_again_by_itself_and_sooner_with_ok`.
4. **The code on screen while nothing polled it.** One failed poll (`auth::poll(..).await?`) ended the task; the
   screen kept the code. *Fix:* `PollFailures` waits out 4 failures in a row, the 5th ends with `CodeFailed`. *Test:*
   `worker::a_few_failed_checks_of_the_code_are_waited_out`.
5. **Rows, feeds and season lists that stayed skeletons.** `LoadRow`/`MusicRow`/`LoadHome`/`MusicFeed`/`Episodes`
   failing sent nothing back; the row stayed `requested`, the season id stayed in `requested`, so nothing asked again
   (Home didn't reload on returning either). *Fix:* `RowFailed`, `HomeFailed`, `MusicRowFailed`, `MusicFeedFailed`,
   `EpisodesFailed`, retried with backoff while on screen. *Tests:* `feed::a_row_that_failed_is_asked_again_later_not_never`,
   `home::a_home_that_failed_to_load_is_asked_for_again`, `show::a_list_that_failed_is_asked_for_again_later`.
6. **The Next button dead for the rest of the episode.** `Adjacent` returned early on a `ctx()` error without an
   answer; `adjacent` stayed `Some`, and `ask_adjacent` ignores presses while it is. At the end, the player sat on the
   last frame. *Fix:* `Adjacent` is always answered (`failed: true` when it couldn't look); the page clears `adjacent`,
   says so, and closes at the end. *Test:* `player::a_next_episode_that_couldnt_be_looked_up_doesnt_jam_the_button`.
7. Marking a season watched failing left `marking` on (the button disabled). *Fix:* `EpisodesFailed` clears it.

### SM-2 (#3) — A network or clock problem at launch counted as being signed out (high)

`Session::restore` returned `Ok(None)` ("expired or revoked: sign in again") for **every** login error except
`client_inactive`: DNS, TLS (the wrong-clock failure), timeouts, 5xx. A working saved session went to the sign-in
screen, which then failed the same way (SM-1.2). *Fix:* `session::refused()` tells a refusal (`Authentication`,
400/401/403) from everything else, which is now an error (`StartFailed`, retried) with the session left on disk.
*Test:* `session::only_a_refused_token_means_signing_in_again`.

### SM-3 (#4) — Answers landing on screens that didn't ask for them (medium)

1. **Another profile's (or order's) rows in Home.** `Row(index, cards)` was taken by index alone. A row still loading
   when the profile changed, or when "continue watching first" flipped the order, filled the new Home's row `index`
   (another spec, under another title); a late `Home(specs)` could replace the new order. *Fix:* every home/music load
   has a key (`next_key`) that its answers carry; others are dropped. *Test:*
   `home::rows_from_an_earlier_load_dont_land_in_this_one`.
2. **Back on the profile skeleton quit the app**, since it was `Starting`. *Fix:* `Switching(id)`, where Back goes to
   the profiles. *Test:* `app::back_while_a_profile_loads_goes_back_to_the_profiles_and_its_late_answer_is_dropped`.
3. **`ProfileReady` opened the catalog from whatever screen was up**, and a failed switch only got back to the
   profiles if fetching them again worked. *Fix:* only `Switching(same id)` takes it; `ProfileFailed(id)`. *Tests:*
   the one above, and `app::a_profile_that_couldnt_be_switched_to_leaves_the_profiles_up`.
4. **Profiles after signing out.** A `send_profiles` still running when `SignOut` took the session could deliver the
   old account's profiles after `NeedsSignIn`, putting the profile picker up with no session. *Fix:* `session_gen`
   (I7). (No unit test: it needs the network; the check is two lines in `send_profiles`.)

### SM-4 (#5) — Playback that couldn't be cancelled, and starts that blocked the worker (medium)

1. **Leaving while a video was being opened** still licensed it, loaded a pipeline and opened a stream (which counts
   against the account's streams) until the UI dropped the unwanted answer; the next video waited for that pipeline to
   be unloaded. *Fix:* `StopPlay{request}` on leaving; `PlayRequests` aborts what's being opened and drops a late
   result in the worker. *Tests:* `player::leaving_stops_what_was_still_being_opened`,
   `worker::a_stop_that_runs_before_its_play_still_stops_it`.
2. **The older of two requests for the same version won.** `Playback(id, ..)` was taken if `requested == id &&
   playback.is_none()`: changing subtitles or quality twice quickly asked for the same `id` twice, the first answer
   (old settings) was taken and the second dropped, after waiting 5 s for the decoder and loading anyway. *Fix:*
   requests carry a key; only the newest is answered, older tasks are aborted whatever order they run in. *Tests:*
   `player::only_the_newest_request_for_a_version_is_answered`,
   `worker::a_newer_play_request_cancels_an_older_one_whatever_order_they_run_in`.
3. **`Player::start` blocked a Tokio worker thread** (the runtime has two) for up to 5 s in `take_decoder`'s condvar
   wait, plus the synchronous luna load: pictures and catalog requests stalled during every start. *Fix:*
   `spawn_blocking`.

### SM-5 (#6) — Dependency advisories (low)

`cargo audit`: `serde_json` 1.0.154 (RUSTSEC-2026-0649/0650/0659), `url` 2.5.8 (RUSTSEC-2026-0592) and `cookie`
0.18.2 (RUSTSEC-2026-0594) bumped to fixed versions. Left: `rsa` (RUSTSEC-2023-0071), `crypto-bigint`
(RUSTSEC-2026-0387) and `curve25519-dalek` (RUSTSEC-2026-0620, AVX-512 only) come in through `jsonwebtoken`, which
crunchyroll-rs only uses for `insecure_decode` (reading a claim from the access token, no signatures), so none of their
code runs; `chrono` and `ttf-parser` are unmaintained, not vulnerable.

### Settings that weren't connected (December 2026)

- **Subtitles: "Drawn by the app"** was read by nothing: every choice played burned-in subtitles. It now draws them
  (above), and is the default; settings version 1 moves everyone to it once.
- **Video quality: "4K (2160p)"** played at 1080p (the cap in `max_height`; Crunchyroll has nothing taller): gone,
  saved ones moved to 1080p. **"Automatic"** never adapted (one rendition for the whole video); it now does (§9).
- **Subtitle size** and **Subtitle timing** (−1 s to +1 s) added for drawn subtitles.
- The rest (previews, skip button, controls size, detailed log, first row, lite, clock, resolution, top bar tabs,
  interface language, the profile's languages, open last profile) are read where they say.

### Checked and fine

- Grids, shows, artists, episode ratings and skip events take answers by key or id.
- Pictures retry with backoff (§11).
- The CDM only calls in on its own thread; the engine serialises pipelines (§9, §10).
- What's on disk is written atomically (`.tmp` + rename); the session file is 0600.

## Security and privacy review (December 2026)

- **Network:** only Crunchyroll (`www.crunchyroll.com`, `static.crunchyroll.com`, `imgsrv.crunchyroll.com`, the
  license proxy `cr-license-proxy.prd.crunchyrollsvc.com`, the stream CDNs its API hands out) and one file on GitHub:
  `crunchy-labs/artifacts/credentials.json`, the Android TV app's client id, sent only to Crunchyroll. No analytics,
  no telemetry, no other hosts.
- **Credentials:** the refresh token and device id in `session.json` (mode 0600) in the app's data folder; signing
  out removes the token from disk (Crunchyroll isn't told). Logs cut signed links' queries (`without_queries`) and
  never print tokens.
- **The system:** no processes are started; files are only written in the app's data folder (settings, session,
  picture cache, logs). The native parts: dlopen of the TV's Widevine and media libraries, and the `LSRegister`
  fallback (`src/luna.rs`), which only re-registers the Widevine wrapper anonymously when its own name is refused.
- **TLS:** rustls with the system's roots; no verification is turned off anywhere.
- **Trust:** `credentials.json` is third-party content fetched at run time; a bad one can only make sign-in fail.
