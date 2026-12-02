# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## Quick Start

```bash
cp .env.example .env
cargo run
```

## Development Commands

```bash
cargo run                     # debug build + app window
cargo test                    # unit tests (db, realtime parsing, formatting)
cargo clippy                  # lints; keep at zero warnings
cargo fmt                     # format
cargo build --release         # optimized binary: target/release/pinto-chat
```

**Preview mode** (debug builds only): sample data, no network, never reads the real session or database. Use it to check UI without signing in.

```bash
PINTO_PREVIEW=list cargo run        # chat list
PINTO_PREVIEW=room cargo run        # open conversation
PINTO_PREVIEW=room-dark cargo run   # dark theme
PINTO_PREVIEW=settings cargo run    # settings page
```

## Project Architecture

**Pinto Desktop** is a local-first, realtime chat app: one native Rust binary built on **GPUI Kit** (`gpui-kit` 0.10 = GPUI + GPUI Base + GPUI Component), SQLite for local data, WebSocket for realtime. It replaced an earlier Tauri + Vue build (still in git history before the move).

### Stack
- **UI**: `gpui-kit` (`use gpui_kit::*;` is GPUI; components under `gpui_kit::component`, Lucide icons via `gpui_kit::assets::IconName`)
- **HTTP**: `ureq` (blocking), always called inside `cx.background_spawn`
- **Realtime**: `tungstenite` on dedicated threads, events sent over `futures` channels
- **Database**: `rusqlite` (bundled SQLite)
- **Auth**: JWT (email/password or QR confirmation from the mobile app)

### Architectural rules

**Local-first source of truth**: chats and messages are written to SQLite first. `Store`'s in-memory lists are a view for rendering. Opening a chat reads SQLite; the API is only asked when the cache is empty.

**One state entity**: `store::Store` (an `Entity<Store>`) replaces the old Pinia stores. Views hold `Entity<Store>`, observe it, and call its methods. Views keep UI-only state (scroll handles, input entities, open menus, reply target).

**Threading**: never block the UI thread. Network calls go through `cx.background_spawn(...)` and results are applied with `this.update(cx, ...)`. WebSocket threads never touch UI state; a GPUI task drains their channel and calls into `Store`.

**Realtime flow**: WS frame → `Store::on_frame` → write SQLite → update in-memory view → `cx.notify()` / `StoreEvent`.

**Offline outbox**: text sends go to `pending_outbox` before the request; failures mark the row and message `failed`; `flush_outbox` retries on sign-in and every reconnect. Failed bubbles offer a retry.

## Directory Structure

```
src/
├── main.rs        app start, bundled assets and fonts, window options
├── env.rs         configuration + constants (source of truth for URLs)
├── models.rs      Chat, Message, UserProfile, normalizers from API JSON
├── api.rs         HTTP client and endpoints
├── db.rs          SQLite schema, migrations and queries (+ tests)
├── persist.rs     session.json and settings.json in the app data dir
├── realtime.rs    chat and QR WebSocket threads (+ tests)
├── store.rs       app state: auth, chats, messages, settings, images
├── format.rs      Thai date/time/size formatting (+ tests)
├── theme.rs       DESIGN.md palette (light + dark) mapped onto gpui-component
└── ui/
    ├── mod.rs     root view: screen switching, theme sync, toasts, notifications
    ├── login.rs   QR login and email/password
    ├── shell.rs   rail, chat list, user menu
    ├── room.rs    header, messages, bubbles, menus, composer
    ├── settings.rs
    └── widgets.rs avatar, icon, badges, drag regions
assets/
├── fonts/         IBM Plex Sans Thai (Regular, Medium, SemiBold), embedded
├── images/        logo, chat wallpaper pattern, embedded
└── icons/         app icons from the mobile app's logo: icon.icns (macOS grid,
                   824px rounded square + shadow), icon.ico (Windows tile,
                   16–256px), icon.png, tray.svg (logo without background)
```

## Key Implementation Details

### Environment
`env::Env::load()` reads `.env` then the process env. Names: `PINTO_API_BASE_URL`, `PINTO_WS_URL`, `PINTO_QR_AUTH_WS_URL` (old `VITE_PINTO_*` names are still accepted). WS and QR URLs are derived from the API URL when unset. With nothing set, the API defaults to dev, or to `PINTO_BUILD_API_BASE_URL` read at compile time (CI sets it to `https://api.pinto-app.com`, so built apps use production).

### Data location
`~/Library/Application Support/com.pinto.chat-desktop/` (same identifier as the old Tauri build, so existing `pinto-chat.sqlite` opens as is): `pinto-chat.sqlite`, `session.json` (tokens), `settings.json`.

### Authentication
- **Email/password**: `POST /api/auth/login` → store tokens → `GET /v1/users/profile`.
- **QR**: `realtime::spawn_qr_socket` opens `/ws/auth/qr` → `init` gives `session_id` + expiry → render QR of `{type_mode:'scan_login', session_id}` → mobile confirms via `/api/auth/qr/confirm` → `login_success` delivers tokens → `Store::login_with_tokens`. Expired sessions reconnect after 3 s.

### Database schema
Created in `db::MIGRATIONS` (idempotent `CREATE ... IF NOT EXISTS`): `app_meta`, `users`, `chats`, `chat_participants`, `messages`, `message_read_states`, `pending_outbox`, `typing_states`, `bot_generating_states`. Add a table by appending to `MIGRATIONS` and adding query methods on `Db`, with a test.

### WebSocket
`/v1/ws/chat?token=...&protocol=v2`. v2 frames are `{ v: 2, event_id, type, chat_id, sequence_id, occurred_at, data }`; `realtime::parse_chat_frame` merges the envelope's `chat_id`/`sequence_id` into `data`, and `Store` drops repeated `event_id`s. v1 `{ type, data }` frames are still read. Frames over 512 bytes arrive as binary gzip (optional `0xef` prefix), decoded by `realtime::decode_binary`. `Store::on_frame` handles both names of each event: new message, typing, read / read-all, edited, unsent, reaction, message pinned/unpinned, `chat_pin_update`, online status. Each received message is acknowledged with a `message_delivered_ack` text frame through `SocketHandle::send`. Typing is still sent over HTTP (`POST /v1/chats/typing`). Reconnect delays 1/2/5/10/30 s.

### Message actions (server)
Edit (`PUT .../messages/{id}`), unsend (`DELETE .../unsend`), reactions (`POST .../reactions`, one per person), pin message (`POST .../pin`, `DELETE .../pinned-message`), forward (`forward_from_chat_id` + `forward_from_message_id` on the send form), @mentions (`mentions` form field, from `Store::mentions_in`). Chat pin (max 5), delete chat and mute go to the server too. Reactions, `read_by`, `forwarded_from` and `is_deleted` live in the message's `raw_json` (`Message::patch_raw`). Actions are optimistic and roll back with a toast on failure (`Store::remote`). Opening a chat loads `GET /v1/chats/{id}` for members, mute and the pinned message; presence comes from `GET /v1/chats/online-status` every 60 s.

### Images
Remote avatars and image messages are fetched by `Store::image(url, cx)` (bytes via `Api::fetch_bytes`, cached as `Arc<Image>`); it returns `None` until loaded.

## Design System

**Read DESIGN.md before editing UI.** Colors, type and spacing come from there; `theme.rs` holds them as `Palette` (read with `cx.palette()`).

- Primary `#2ECC71`, tint `#EAFBF1`; warm ink text (`#433D4D` ramp); paper-flat, hairline borders, no glows or gradients.
- Font: IBM Plex Sans Thai, weights 400/500/600.
- Spacing on a 4px grid; icons are Lucide at one size per context.
- Own message bubbles use dark ink on the green (white on `#2ECC71` fails contrast).
- After changing `theme.rs`, rebuild `theme.tokens` from `colors` (already done in `theme::apply`) or components keep stale colors.
- Verify UI changes with preview mode and a screenshot.

## Common Tasks

**Add an API endpoint**: method on `Api` in `api.rs` returning `ApiResult<T>`; call it from `Store` inside `cx.background_spawn`.

**Add a screen**: view in `src/ui/`, add a variant to `Screen` in `ui/mod.rs`, navigate via an event the root subscribes to.

**Notifications**: `Store::on_new_message` emits `StoreEvent::Notify { chat_id, title, body }` for messages from others unless the chat is open with the window in front (muted chats only when you are @mentioned). The root view (`ui/mod.rs`) always posts it to the OS notification centre, and with the window in front also shows a banner inside it; both open the chat on click. `PINTO_PREVIEW=room-notify scripts/dev-app.sh` posts a fake group message every 8 s to try it.

**System tray** (`src/tray.rs`, macOS and Windows via `tray-icon`): the vector logo `assets/icons/tray.svg` rendered with `resvg` (macOS: black template from the letter layer, recoloured by the menu bar; Windows: full colour), with the unread count (menu bar title on macOS, tooltip on Windows), a menu with open, up to 5 unread chats, a notifications toggle and quit. Closing the window keeps the app running (hidden on macOS, minimized on Windows) when `settings.close_to_tray` is on; the Dock icon or tray brings it back. `cx.set_app_identity` in `main.rs` gives Windows the AppUserModelID its toasts need.

**Attachments and images**: pasting (⌘V / Ctrl+V) an image or copied files, dropping files on the conversation, or the paperclip all queue files above the composer as thumbnails (`RoomView::pending`); Enter or send uploads them. Pasted images are written to `$TMPDIR/pinto-chat-paste/` first. Clicking an image opens `ui/viewer.rs`, one reused window with the picture, a strip of every image in the chat, arrow keys, copy and save. Image bubbles are sized from `media.width/height` or the file header (`store::image_dims`); GIFs from the phone carry their URL in `content` (`Message::image_url`).

**End-to-end encryption** (`src/e2ee/`, a port of the phone's `lib/shared/e2ee`): `device.rs` is the phone's `pinto-e2ee` crate (vodozemac Olm + Megolm) vendored as is; keep the two in step. On sign-in `e2ee::start` registers this install as a device of the user (`POST /v1/chat/e2ee/devices`, one-time keys topped up to 50) and reads its inbox (`GET /v1/chat/e2ee/to-device`); the WS event `e2ee:to_device` and each reconnect read it again, then `Store::open_locked` opens every stored message it now can and fixes the previews. `Message::from_value` and `Chat::from_value` open envelopes (`{"alg":"pinto.megolm.v1",...}`) as they are read, so SQLite holds the text; an opened message carries `e2ee: true` in `raw_json` (`Message::e2ee`) and cannot be edited or forwarded. Device state: `<data dir>/e2ee/<user id>.json` (sealed) + `<user id>.key`. Sending encrypted is opt-in like the phone's `E2EE_ENABLED`: with `PINTO_E2EE_ENABLED=true`, text sends in an E2EE room (detail `e2ee`, else no bot member) share this device's room key with every member device (`/keys`, `/keys/claim`, `/to-device`) and post `message_type: encrypted`; a failure fails the send rather than falling back to plain text.

**Sound**: `src/sound.rs` (rodio) plays a synthesized chime with each new-message notification, at most once per 1.2 s; `settings.sound_enabled` turns it off.

**Debug realtime**: run with `RUST_LOG=debug cargo run`; socket errors log from `realtime.rs`.

## Known Limitations / TODOs

- Thai line breaking only at spaces (no ICU4X Thai segmenter in this build).
- Composer is single-line (Enter sends).
- E2EE: a message sent before this install registered as a device stays locked ("ข้อความที่เข้ารหัส"): its room key never reached it. The phone forwards older keys to a new device of the same user when it next starts; otherwise only the sender re-sharing the key opens it. A new message can show locked for a moment (and its notification says so) until the inbox read that follows `e2ee:to_device` finishes.
- E2EE keys are sealed with a key file next to them, not the OS keychain; decrypted text is stored in SQLite as plain text.
- macOS system notifications only work from an `.app` bundle (`UserNotifications` is off under `cargo run`). Use `scripts/dev-app.sh` to run the debug build as `Pinto Desktop Dev.app`; the first notification asks for permission.
- No sync conflict resolution (last write wins), no encryption at rest, no message search.
- Local-only (this device, no sync): wallpaper, media/files/links panel, chat export, "delete for me".
- Not built yet: groups (create, info, members, roles, invite links), server media gallery, multi-select, jump to date, video/GIF/link cards, bot generating state, streaks.
- Edits, unsends and reactions made while the app was closed only show once the message is fetched again (opening a chat reads SQLite first).
- @mentions sent from the outbox retry go without the `mentions` field.
- Outbox auto-resend covers messages under 24 h with fewer than 5 attempts, one at a time, stopping on 429; older ones wait for a manual retry.
