# Luna Shell

The **Luna** desktop shell — panel, application launcher, OSD, notifications, lock screen,
keyring, PolicyKit agent, account helper, privacy monitor and audio equalizer — built on
[libLuna](https://github.com/LunaDesktop/libLuna) for the **Selene** Wayland compositor.

## Binaries

| Binary | Role |
| --- | --- |
| `luna-panel` | Desktop panel |
| `luna-desktop` | Desktop background and shell integration |
| `luna-shell` | Session shell entry point |
| `luna-apps` | Application launcher |
| `luna-polkit` | PolicyKit authentication agent |
| `luna-lock` | Lock screen |
| `luna-keyring` | Keyring helper |
| `luna-eq` | Audio equalizer |
| `luna-accounts` | Account and password helper |
| `luna-security` | Privacy monitor and access control |

## Building

```sh
cargo build --release --locked --bins
cargo test --locked
```

The session launcher and desktop entries live in the monorepo `de/session/` directory.

## Documentation

- Session and environment overview: [`de/README.md`](https://github.com/LunaDesktop/monorepo/blob/main/de/README.md)
- Settings documentation: [`docs/settings.md`](https://github.com/LunaDesktop/monorepo/blob/main/docs/settings.md)
- Project page: <https://luna.paganlinux.eu/>

## Screenshots

Luna desktop and launcher on Selene (live session, English UI):

![Luna desktop and launcher](docs/images/demo-desktop-launcher.gif)

![Luna desktop](docs/images/luna-desktop.png)

![Luna panel](docs/images/luna-panel-idle.png)

![Luna launcher](docs/images/luna-launcher-grid.png)

![Quick panel](docs/images/quick-panel.png)

![Lock screen](docs/images/luna-lock.png)

![Notifications](docs/images/luna-popup-notifications.png)

![Calendar](docs/images/luna-popup-calendar.png)

## License

GNU GPL v3.0 or later (`GPL-3.0-or-later`) — full text in [`LICENSE`](LICENSE).
© 2026 Luna Project.
