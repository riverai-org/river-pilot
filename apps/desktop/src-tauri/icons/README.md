# Native Liquid Glass icon

`Pilot.icon` is the editable Icon Composer source. Its background is an explicit
sRGB gradient from `#1A3778` to `#080E30`. The white vector mark preserves the
approved 99/1024 thickness, −12px spacing adjustment, and 80% size. Icon Composer
provides the highlights and shading (18% translucency, 25% neutral shadow);
no glass borders or shadows are painted into the SVG.

Release builds compile `Pilot.icon` with Xcode 26 or newer and include the
resulting `Assets.car` in the app's Resources directory. `CFBundleIconName`
selects `Pilot` from this catalog; the existing `icon.icns` remains the
older-macOS fallback. Development bundles retain their DEV icon.
Android/Linux assets are unchanged.

To regenerate with Xcode 26 or newer, from this directory:

```sh
icon_build=$(mktemp -d)
xcrun actool Pilot.icon --compile "$icon_build" --platform macosx \
  --minimum-deployment-target 14.0 --app-icon Pilot \
  --output-partial-info-plist "$icon_build/Info.plist" \
  --output-format human-readable-text
open "$icon_build"
```

After editing the source, also copy the complete `Pilot.icon` directory to the
iOS app's `River Pilot/AppIcon.icon`. Xcode includes it through the synchronized app
group and the existing `ASSETCATALOG_COMPILER_APPICON_NAME = AppIcon` setting.
Keep the existing AppIcon asset catalog for older toolchains. Preview Default,
Dark and Mono appearances in Icon Composer when the design changes.

## The icon in the repository's README

`liquid-glass.png` is `Pilot.icon` as macOS 26 draws it, 512 px on a clear
ground, and is what the repository's `README.md` shows. It was drawn from the
compiled `Assets.car` (the system's icon for a bundle whose
`CFBundleIconName` is `Pilot`), which goes larger than the 256 px that
`Pilot.icns` stops at. Icon Composer's own export of `Pilot.icon` for macOS at
512 px gives the same picture: after changing `Pilot.icon`, export it again
over this file.

## A theme's own Dock icon

`Sortie.icon` is the Icon Composer source of the Genesis theme's icon: the
mark over the theme's hexagon floor and rings, on black, inside an orange
border. `Sortie.icns` is that source compiled, and is what the app carries:
while a window wears the theme, the running app's Dock icon is set to it
(`src/dock_icon.rs`), and the bundle's own icon is put back when the theme
comes off. The bundle's icon, which Finder and a closed app show, is never
this one.

To regenerate `Sortie.icns` with Xcode 26 or newer, from this directory:

```sh
icon_build=$(mktemp -d)
xcrun actool "$PWD/Sortie.icon" --compile "$icon_build" --platform macosx \
  --minimum-deployment-target 14.0 --app-icon Sortie \
  --output-partial-info-plist "$icon_build/Info.plist" \
  --output-format human-readable-text
cp "$icon_build/Sortie.icns" Sortie.icns
```

## System tray icon

`tray-template.png` (`72×72` monochrome black + alpha) is rasterized from
`Pilot.icon/Assets/Mark.svg` for the Windows and Linux (`StatusNotifierItem`)
tray icon (`src/tray.rs`), which renders it as white with a subtle dark
hairline outline on a transparent background so it stays legible on dark,
light, translucent, accent-colored, and high-contrast taskbars and panels. When
Needs-you items or unread threads are waiting, `src/tray.rs` composites an
amber (`#eeb02e`) or blue (`#3b82f6`) notification dot with a dark contrast
ring in the top-right corner of the outlined mark. macOS has no tray icon.
