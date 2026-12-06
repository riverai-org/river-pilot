#!/usr/bin/env bash
# Draw the background of the disk image window (background.py) as
# background.png beside it, with AppKit's SVG renderer, so nothing but macOS
# is needed. Run it after editing background.py or the hosted sign-in preset, and commit
# the PNG; release.sh puts it in the disk image.
#
# Only at 1x: Finder draws a disk image's background one pixel to a point
# whatever its resolution says, so a 2x picture, alone or as the second image
# of a HiDPI TIFF, shows at twice its size from the bottom left.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

cat > "$work/render.swift" <<'SWIFT'
import AppKit

let arguments = CommandLine.arguments
guard arguments.count == 4, let image = NSImage(contentsOfFile: arguments[1]),
      let scale = Int(arguments[3]) else {
  FileHandle.standardError.write("Usage: render.swift SVG PNG SCALE\n".data(using: .utf8)!)
  exit(1)
}
let width = Int(image.size.width) * scale, height = Int(image.size.height) * scale
let bitmap = NSBitmapImageRep(
  bitmapDataPlanes: nil, pixelsWide: width, pixelsHigh: height, bitsPerSample: 8,
  samplesPerPixel: 4, hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB,
  bytesPerRow: 0, bitsPerPixel: 0)!
// 72 dots per inch at 1x, so Finder lays the picture out at its point size.
bitmap.size = image.size
NSGraphicsContext.saveGraphicsState()
NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: bitmap)
image.draw(in: NSRect(x: 0, y: 0, width: width, height: height))
NSGraphicsContext.restoreGraphicsState()
try bitmap.representation(using: .png, properties: [:])!.write(to: URL(fileURLWithPath: arguments[2]))
SWIFT

python3 "$here/background.py" "$work/background.svg"
swift "$work/render.swift" "$work/background.svg" "$here/background.png" 1
