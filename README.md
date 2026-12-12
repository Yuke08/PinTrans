# PinTrans

Windows 10/11 minimalist screenshot pinning × WeChat-style in-place OCR & in-place overlay translation desktop app built with **Tauri v2**, **Rust**, **React**, and **Tailwind CSS v4**.

Windows 10/11 极简截图贴图 × 微信式原位 OCR 选字与原位覆盖翻译开源桌面工具（MIT License）。

## Features

- **Instant Frozen Capture (`/capture`)**: Pre-warmed hidden WebView overlay, physical-pixel multi-monitor mixed-DPI screen capture, Win32 smart window detection, 11×11 pixel magnifier & color picker, and non-destructive vector annotations (Rect / Arrow / Mosaic / Text / Undo-Redo).
- **Minimalist Always-on-Top Pin (`/pin`)**: Frameless borderless floating windows with drag, wheel zoom, `Ctrl+Wheel` opacity adjustment with translucent HUD, double-click / `Esc` close, and instant WebView memory cleanup.
- **Fluent Settings Center (`/settings`)**: Windows 11 Fluent 2 light/dark theme, `zh-CN` / `en-US` i18n, global shortcut recorder, tray integration, launch at startup, and decoupled OCR/Translation provider configuration.
- **Privacy First**: No local screenshot or translation history database; API keys protected by Windows DPAPI.

## Development

```bash
pnpm install
pnpm tauri dev
```

## License

[MIT](./LICENSE)
