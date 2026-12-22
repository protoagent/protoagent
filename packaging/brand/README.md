# protoagent Brand & Icon Kit

Unified geometric `|>` / `P` icon set derived from a single vector master (`packaging/protoagent.svg`, `viewBox="0 0 64 64"`).

## System & In-App (wired into build & installers)

- `packaging/protoagent.svg` — System app icon (Linux `hicolor/scalable/apps`, Homebrew Formula, and `scripts/bundle-macos.sh` → `protoagent.icns`).
- `crates/ui/assets/icon.png` — 256×256 transparent RGBA PNG embedded in `protoagent-ui` (window icon, top header, and Settings → About).

## Brand SVGs (`packaging/brand/`)

- `protoagent-icon.svg` — Full app icon tile (obsidian squircle + satin white pillar + luminous coral/terracotta `>`).
- `protoagent-mark-dark.svg` — 2-color flat geometric mark (`#edeef0` + coral `#e88462`) for dark backgrounds.
- `protoagent-mark-light.svg` — 2-color flat geometric mark (`#111318` + terracotta `#d95d39`) for light backgrounds.
- `protoagent-mark-mono.svg` — Single-color `currentColor` mark for CSS theming, tray/menubar, and monochrome badges.

## Website (`packaging/brand/web/`)

- `favicon.svg` — Scalable SVG favicon.
- `favicon.ico` — Multi-size ICO (16×16, 32×32, 48×48).
- `favicon-32x32.png` — 32×32 PNG fallback.
- `apple-touch-icon.png` — 180×180 opaque full-bleed obsidian icon for iOS home screen.
- `icon-192.png` / `icon-512.png` — Transparent RGBA PNGs for web app manifests / hero sections.

```html
<link rel="icon" href="/favicon.ico" sizes="48x48">
<link rel="icon" href="/favicon.svg" type="image/svg+xml">
<link rel="apple-touch-icon" href="/apple-touch-icon.png">
```

## GitHub (`packaging/brand/github/`)

- `avatar-512.png` / `avatar-1024.png` — Full-bleed dark obsidian square avatars (clean circular/rounded crop on GitHub orgs/profiles without double borders).
- `social-preview-1280x640.png` — Ready-to-upload repository Social Preview (Settings → General → Social preview).
- `readme-icon-128.png` — 128×128 transparent icon for README headers.
