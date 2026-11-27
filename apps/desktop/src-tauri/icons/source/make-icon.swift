// Draws the app icon masters:
//   swift make-icon.swift mac <out.png>        Apple's grid: 824 px tile on 1024, soft shadow
//   swift make-icon.swift windows <out.png>    the same tile with tight margins, no shadow
//   swift make-icon.swift full-bleed <out.png> square, no corners (iPhone, Android, Store squares)
//   swift make-icon.swift android-foreground <out.png>  the mark alone on transparent, for the
//                                              Android adaptive icon's foreground layer
//
// A sibling of the BitSpring icons: the same slate tile and thin gold line. The audio player
// winds a disc, the video player winds a play triangle; this one nests download arrows, each
// smaller than the last, closing in on the tip.

import AppKit

let args = CommandLine.arguments
let mode = args.count > 1 ? args[1] : "mac"
let output = args.count > 2 ? args[2] : "\(mode).png"

let size: CGFloat = 1024
let space = CGColorSpace(name: CGColorSpace.sRGB)!
let context = CGContext(
    data: nil, width: Int(size), height: Int(size), bitsPerComponent: 8, bytesPerRow: 0, space: space,
    bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)!

func color(_ hex: UInt32, _ alpha: CGFloat = 1) -> CGColor {
    CGColor(
        colorSpace: space,
        components: [CGFloat((hex >> 16) & 0xFF) / 255, CGFloat((hex >> 8) & 0xFF) / 255, CGFloat(hex & 0xFF) / 255, alpha])!
}

// The tile, and how big the mark is inside the canvas, for each framing.
let tile: CGRect
let corner: CGFloat
let scale: CGFloat  // 1 = the Mac framing
switch mode {
case "windows":
    tile = CGRect(x: 16, y: 16, width: 992, height: 992)
    corner = 200
    scale = 992 / 824
case "full-bleed":
    tile = CGRect(x: 0, y: 0, width: 1024, height: 1024)
    corner = 0
    scale = 1.15
case "android-foreground":
    // No tile: the launcher paints ic_launcher_background behind it. The outer arrow's
    // corners stay inside the adaptive icon's safe circle (66 of 108 dp across).
    tile = .zero
    corner = 0
    scale = 0.9
default:
    tile = CGRect(x: 100, y: 100, width: 824, height: 824)
    corner = 186
    scale = 1
}
let tilePath = CGPath(roundedRect: tile, cornerWidth: corner, cornerHeight: corner, transform: nil)

if mode == "mac" {
    context.saveGState()
    context.setShadow(offset: CGSize(width: 0, height: -10), blur: 28, color: color(0x000000, 0.35))
    context.addPath(tilePath)
    context.setFillColor(color(0x16232A))
    context.fillPath()
    context.restoreGState()
}

if mode != "android-foreground" {
    context.saveGState()
    context.addPath(tilePath)
    context.clip()
    let slate = CGGradient(colorsSpace: space, colors: [color(0x2A3B45), color(0x121D23)] as CFArray, locations: [0, 1])!
    context.drawLinearGradient(slate, start: CGPoint(x: 512, y: tile.maxY), end: CGPoint(x: 512, y: tile.minY), options: [])
    context.restoreGState()
}

/// A closed polygon with every corner rounded by tangent arcs.
func rounded(_ points: [CGPoint], radius: CGFloat) -> CGPath {
    let path = CGMutablePath()
    let n = points.count
    path.move(to: CGPoint(x: (points[n - 1].x + points[0].x) / 2, y: (points[n - 1].y + points[0].y) / 2))
    for i in 0..<n {
        path.addArc(tangent1End: points[i], tangent2End: points[(i + 1) % n], radius: radius)
    }
    path.closeSubpath()
    return path
}

/// The point the arrows close in on, as a fraction of an arrow's height above its tip: inside
/// the head, so the small arrows gather there instead of piling into the tip.
let focus: CGFloat = 0.27

/// A download arrow `height` tall pointing down, placed so that `focus` sits on the origin
/// (CG's y runs up, so the tip is below).
func arrow(height h: CGFloat) -> [CGPoint] {
    let head = h * 0.46, headHalf = h * 0.42, shaftHalf = h * 0.15
    return [
        CGPoint(x: 0, y: 0), CGPoint(x: headHalf, y: head), CGPoint(x: shaftHalf, y: head),
        CGPoint(x: shaftHalf, y: h), CGPoint(x: -shaftHalf, y: h), CGPoint(x: -shaftHalf, y: head),
        CGPoint(x: -headHalf, y: head),
    ].map { CGPoint(x: $0.x, y: $0.y - h * focus) }
}

// The winding: each arrow a little smaller than the last, all closing in on the focus. The
// outer arrow is centred in the canvas.
let strokes = CGMutablePath()
let outer = 600 * scale
let centre = CGAffineTransform(translationX: 512, y: 512 - outer * (0.5 - focus))
let count = 12
for i in 0..<count {
    let t = CGFloat(i) / CGFloat(count - 1)
    let h = outer * pow(0.82, CGFloat(i))
    let outline = rounded(arrow(height: h), radius: h * 0.06)
        .copy(strokingWithWidth: (12 - 5 * t) * scale, lineCap: .round, lineJoin: .round, miterLimit: 4)
    strokes.addPath(outline, transform: centre)
}

// Gold, lit from the upper left like the other two.
context.saveGState()
context.addPath(strokes)
context.clip(using: .winding)
let gold = CGGradient(
    colorsSpace: space,
    colors: [color(0xF0D58C), color(0xD9A441), color(0xB07E22), color(0xE2B95C)] as CFArray,
    locations: [0, 0.4, 0.75, 1])!
context.drawLinearGradient(gold, start: CGPoint(x: 220, y: 860), end: CGPoint(x: 800, y: 170), options: [])
context.restoreGState()

let image = context.makeImage()!
let bitmap = NSBitmapImageRep(cgImage: image)
try! bitmap.representation(using: .png, properties: [:])!.write(to: URL(fileURLWithPath: output))
print("wrote \(output)")
