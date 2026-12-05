# Vexun

A lightweight app for linear viewing of media files.

Choose a folder and scans it and all subfolders, gathering images, animated images, audio, and video into one continuous feed.

![](preview.webp "Preview")

## Features

- Scans a folder and all its subfolders
- Collects images, animated images, audio, and video into one continuous feed
- Subtitles and audio tracks
- Seeking forward and backward
- Volume control
- Filters
- Toggle pixel-art filtering (crisp, no blur)
- Fast one-keystroke copying to the last copy destination

### Example folder structure

```
Photos/
├── 01.jpg                  image
├── 02.png                  image
├── notes.txt               skipped (not media)
├── clip.mp4                video
├── Summer/
│   ├── 03.gif              animated image
│   ├── 04.webp             image
│   ├── readme.md           ⏭skipped (not media)
│   └── song.mp3            audio
└── Archive/
    ├── 05.avif             image
    ├── 06.mkv              video
    └── data.json           skipped (not media)
```

### Resulting order

```
1. Photos/01.jpg
2. Photos/02.png
3. Photos/clip.mp4
4. Photos/Summer/03.gif
5. Photos/Summer/04.webp
6. Photos/Summer/song.mp3
7. Photos/Archive/05.avif
8. Photos/Archive/06.mkv
```

Text and other non-media files (`notes.txt`, `readme.md`, `data.json`) are ignored and do not appear in the feed.

## Keyboard Shortcuts

| Shortcut | Action |
|---|---|
| `F11` | Fullscreen |
| `Space` | Pause/Play |
| `Ctrl + →` | Seek forward |
| `Ctrl + ←` | Seek backward |
| `Ctrl + ↑` | Volume up |
| `Ctrl + ↓` | Volume down |
| `→` | Next file |
| `←` | Previous file |
| `Shift + S` | Copy to last copy destination |

## Built with

- [Slint](https://slint.dev/) — UI
- [FFmpeg](https://ffmpeg.org/) — media handling

## License

Licensed under the GNU GPLv3.

## Building from source

1. Follow the [`ffmpeg_next`](https://crates.io/crates/ffmpeg-next) setup instructions.
2. Build the project with `cargo build --release`.
