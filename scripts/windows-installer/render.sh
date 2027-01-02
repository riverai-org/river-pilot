#!/usr/bin/env bash
# Draw the pictures of the Windows installers, in the look of River Pilot's website:
# its navy ground, its rapids (rapids.webp) and headline (headline.svg), with the
# mark of the app's icon. AppKit draws them, so nothing but macOS is needed. Run it
# after editing any of these, and commit the bitmaps; package-windows-app.ps1
# hands them to the packager.
#
# NSIS (FitControl) and WiX stretch these 24-bit bitmaps to the DPI-scaled
# dialog controls, so we render at 2x to stay crisp on HiDPI displays.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

icon_svg="$here/../../apps/desktop/src-tauri/icons/icon.svg"
# The icon's white mark alone, cut to its edges.
mark=$(perl -0ne 'print $1 if /(<g fill="#FFFFFF".*?<\/g>)/s' "$icon_svg")
[ -n "$mark" ] || { echo "icon.svg has no white mark" >&2; exit 1; }
cat > "$work/mark.svg" <<SVG
<svg xmlns="http://www.w3.org/2000/svg" width="524.7" height="432.8" viewBox="249.6 295.6 524.7 432.8">$mark</svg>
SVG

cat > "$work/render.swift" <<'SWIFT'
import AppKit

let out = CommandLine.arguments[1], mark = load(CommandLine.arguments[2])
let appIcon = load(CommandLine.arguments[3])
let headline = load(out + "/headline.svg"), rapids = load(out + "/rapids.webp")

func load(_ path: String) -> NSImage {
  guard let image = NSImage(contentsOfFile: path) else { fatalError("cannot read \(path)") }
  return image
}

func color(_ hex: Int, _ alpha: CGFloat = 1) -> NSColor {
  NSColor(
    deviceRed: CGFloat(hex >> 16 & 255) / 255, green: CGFloat(hex >> 8 & 255) / 255,
    blue: CGFloat(hex & 255) / 255, alpha: alpha)
}

/// The site's navy, from the top of `area` to its bottom.
func ground(_ area: NSRect) {
  let stops: [(Int, CGFloat)] = [(0x081232, 0), (0x0A193E, 0.3), (0x0F285F, 0.66), (0x16387B, 1)]
  NSGradient(
    colors: stops.map { color($0.0) }, atLocations: stops.map(\.1), colorSpace: .deviceRGB)!
    .draw(in: area, angle: 90)
}

func place(_ image: NSImage, _ area: NSRect) {
  image.draw(
    in: area, from: .zero, operation: .sourceOver, fraction: 1, respectFlipped: true,
    hints: [.interpolation: NSImageInterpolation.high.rawValue])
}

func logo(x: CGFloat, y: CGFloat, width: CGFloat) {
  place(mark, NSRect(x: x, y: y, width: width, height: width * mark.size.height / mark.size.width))
}

/// The headline over the rapids, which fade in below it with their boat.
func side(height: CGFloat) {
  let area = NSRect(x: 0, y: 0, width: 164, height: height)
  ground(area)
  let context = NSGraphicsContext.current!.cgContext
  context.saveGState()
  context.clip(to: area)
  context.beginTransparencyLayer(auxiliaryInfo: nil)
  place(rapids, NSRect(x: -60, y: -62, width: 293, height: 293 * 1232 / 680))
  NSGraphicsContext.current!.compositingOperation = .destinationIn
  context.setBlendMode(.destinationIn)
  let fade = CGGradient(
    colorsSpace: CGColorSpaceCreateDeviceRGB(),
    colors: [color(0, 0).cgColor, color(0, 1).cgColor] as CFArray, locations: [0, 1])!
  context.drawLinearGradient(
    fade, start: CGPoint(x: 0, y: 0.34 * height), end: CGPoint(x: 0, y: 0.62 * height),
    options: [.drawsBeforeStartLocation, .drawsAfterEndLocation])
  context.endTransparencyLayer()
  context.restoreGState()
  logo(x: 16, y: 18, width: 30)
  place(headline, NSRect(x: 16, y: 57, width: headline.size.width, height: headline.size.height))
}

/// Clean white banner with the rounded app icon badge on the far right so
/// Windows installer title and description text never collide with dark navy.
func banner(width: CGFloat, height: CGFloat) {
  let size: CGFloat = 38
  let inset: CGFloat = 11
  place(appIcon, NSRect(x: width - inset - size, y: (height - size) / 2, width: size, height: size))
}

let scale = 2

func picture(_ name: String, _ width: Int, _ height: Int, draw: () -> Void) throws {
  let pw = width * scale
  let ph = height * scale
  let bitmap = NSBitmapImageRep(
    bitmapDataPlanes: nil, pixelsWide: pw, pixelsHigh: ph, bitsPerSample: 8,
    samplesPerPixel: 4, hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB,
    bytesPerRow: pw * 4, bitsPerPixel: 32)!
  NSGraphicsContext.saveGraphicsState()
  let context = NSGraphicsContext(bitmapImageRep: bitmap)!.cgContext
  context.translateBy(x: 0, y: CGFloat(ph))
  context.scaleBy(x: CGFloat(scale), y: -CGFloat(scale))
  NSGraphicsContext.current = NSGraphicsContext(cgContext: context, flipped: true)
  NSColor.white.setFill()
  NSRect(x: 0, y: 0, width: width, height: height).fill()
  draw()
  NSGraphicsContext.restoreGraphicsState()

  // An uncompressed 24-bit bitmap: rows from the bottom up, each padded to four bytes.
  let stride = (pw * 3 + 3) & ~3
  var file = Data("BM".utf8)
  func put<T: FixedWidthInteger>(_ value: T) {
    withUnsafeBytes(of: value.littleEndian) { file.append(contentsOf: $0) }
  }
  put(UInt32(54 + stride * ph)); put(UInt32(0)); put(UInt32(54))
  put(UInt32(40)); put(Int32(pw)); put(Int32(ph)); put(UInt16(1)); put(UInt16(24))
  put(UInt32(0)); put(UInt32(stride * ph)); put(Int32(2835)); put(Int32(2835))
  put(UInt32(0)); put(UInt32(0))
  let pixels = bitmap.bitmapData!
  for y in (0..<ph).reversed() {
    for x in 0..<pw {
      let pixel = pixels + (y * pw + x) * 4
      file.append(contentsOf: [pixel[2], pixel[1], pixel[0]])
    }
    file.append(contentsOf: [UInt8](repeating: 0, count: stride - pw * 3))
  }
  try file.write(to: URL(fileURLWithPath: "\(out)/\(name).bmp"))
}

try picture("sidebar", 164, 314) { side(height: 314) }
try picture("header", 150, 57) { banner(width: 150, height: 57) }
try picture("msi-dialog", 493, 312) { side(height: 312) }
try picture("msi-banner", 493, 58) { banner(width: 493, height: 58) }
SWIFT

swift "$work/render.swift" "$here" "$work/mark.svg" "$icon_svg"

# This bitmap is over the repository's 1 MB file limit, so build-windows-app.ps1
# makes it from a PNG.
sips -s format png "$here/msi-dialog.bmp" --out "$here/msi-dialog.png" > /dev/null
rm "$here/msi-dialog.bmp"
