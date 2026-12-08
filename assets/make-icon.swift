// Dessine l'icône d'Oxyterm (macOS : `swift assets/make-icon.swift assets`).
//   icon-macos.png  1024 px, marges et ombre de la grille des icônes macOS
//   icon.png        256 px, pleine taille (fenêtre, Linux)
//   oxyterm.ico     Windows (16 à 256 px)
// Les fichiers produits sont versionnés : la CI Linux et Windows n'a pas Swift.

import AppKit
import CoreGraphics
import Foundation
import ImageIO
import UniformTypeIdentifiers

func rgb(_ r: Int, _ g: Int, _ b: Int, _ a: CGFloat = 1) -> CGColor {
    CGColor(srgbRed: CGFloat(r) / 255, green: CGFloat(g) / 255, blue: CGFloat(b) / 255, alpha: a)
}

/// `macos` : carré arrondi réduit et ombré comme les icônes du Dock ;
/// sinon il occupe presque toute l'image.
func render(size: Int, macos: Bool) -> CGImage {
    let s = CGFloat(size)
    let ctx = CGContext(
        data: nil, width: size, height: size, bitsPerComponent: 8, bytesPerRow: 0,
        space: CGColorSpace(name: CGColorSpace.sRGB)!,
        bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)!
    ctx.setShouldAntialias(true)

    let inset = macos ? s * 100 / 1024 : s * 0.03
    let rect = CGRect(x: inset, y: inset, width: s - 2 * inset, height: s - 2 * inset)
    let w = rect.width
    let radius = w * (macos ? 0.2245 : 0.2)
    let shape = CGPath(roundedRect: rect, cornerWidth: radius, cornerHeight: radius, transform: nil)

    // Fond : dégradé bleu nuit, avec ombre portée pour macOS.
    ctx.saveGState()
    if macos {
        ctx.setShadow(offset: CGSize(width: 0, height: -s * 0.012), blur: s * 0.03, color: rgb(0, 0, 0, 0.45))
    }
    ctx.addPath(shape)
    ctx.setFillColor(rgb(11, 24, 37))
    ctx.fillPath()
    ctx.restoreGState()

    ctx.saveGState()
    ctx.addPath(shape)
    ctx.clip()
    let bg = CGGradient(colorsSpace: nil, colors: [rgb(22, 58, 82), rgb(9, 20, 33)] as CFArray, locations: [0, 1])!
    ctx.drawLinearGradient(bg, start: CGPoint(x: rect.midX, y: rect.maxY), end: CGPoint(x: rect.midX, y: rect.minY), options: [])
    ctx.restoreGState()

    // Traits plus épais aux petites tailles.
    let bold: CGFloat = size <= 24 ? 1.45 : (size <= 48 ? 1.2 : 1)
    let c = CGPoint(x: rect.midX, y: rect.midY)

    // Anneau (le « O ») : dégradé turquoise → bleu ciel.
    let ringRadius = w * 0.30
    let ringWidth = w * 0.085 * bold
    ctx.saveGState()
    ctx.addArc(center: c, radius: ringRadius, startAngle: 0, endAngle: .pi * 2, clockwise: false)
    ctx.setLineWidth(ringWidth)
    ctx.replacePathWithStrokedPath()
    ctx.clip()
    let ring = CGGradient(colorsSpace: nil, colors: [rgb(45, 212, 191), rgb(56, 189, 248)] as CFArray, locations: [0, 1])!
    ctx.drawLinearGradient(
        ring,
        start: CGPoint(x: c.x - ringRadius, y: c.y + ringRadius),
        end: CGPoint(x: c.x + ringRadius, y: c.y - ringRadius),
        options: [])
    ctx.restoreGState()

    // Invite « >_ » au centre.
    let line = w * 0.06 * bold
    let dx = -w * 0.01
    ctx.setLineCap(.round)
    ctx.setLineJoin(.round)
    ctx.setLineWidth(line)
    ctx.setStrokeColor(rgb(255, 255, 255))
    ctx.move(to: CGPoint(x: c.x - w * 0.12 + dx, y: c.y + w * 0.10))
    ctx.addLine(to: CGPoint(x: c.x - w * 0.01 + dx, y: c.y))
    ctx.addLine(to: CGPoint(x: c.x - w * 0.12 + dx, y: c.y - w * 0.10))
    ctx.strokePath()
    ctx.setStrokeColor(rgb(94, 234, 212))
    ctx.move(to: CGPoint(x: c.x + w * 0.04 + dx, y: c.y - w * 0.10))
    ctx.addLine(to: CGPoint(x: c.x + w * 0.14 + dx, y: c.y - w * 0.10))
    ctx.strokePath()

    return ctx.makeImage()!
}

func png(_ image: CGImage) -> Data {
    let data = NSMutableData()
    let dest = CGImageDestinationCreateWithData(data, UTType.png.identifier as CFString, 1, nil)!
    CGImageDestinationAddImage(dest, image, nil)
    CGImageDestinationFinalize(dest)
    return data as Data
}

/// Fichier .ico dont chaque image est un PNG (accepté depuis Windows Vista).
func ico(sizes: [Int]) -> Data {
    let images = sizes.map { png(render(size: $0, macos: false)) }
    var out = Data()
    func u16(_ v: Int) { out.append(contentsOf: [UInt8(v & 0xff), UInt8(v >> 8)]) }
    func u32(_ v: Int) { u16(v & 0xffff); u16(v >> 16) }
    u16(0); u16(1); u16(sizes.count)
    var offset = 6 + 16 * sizes.count
    for (size, data) in zip(sizes, images) {
        out.append(UInt8(size >= 256 ? 0 : size))
        out.append(UInt8(size >= 256 ? 0 : size))
        out.append(0); out.append(0)
        u16(1); u16(32)
        u32(data.count); u32(offset)
        offset += data.count
    }
    for data in images { out.append(data) }
    return out
}

let dir = URL(fileURLWithPath: CommandLine.arguments.count > 1 ? CommandLine.arguments[1] : ".")
try png(render(size: 1024, macos: true)).write(to: dir.appendingPathComponent("icon-macos.png"))
try png(render(size: 256, macos: false)).write(to: dir.appendingPathComponent("icon.png"))
try ico(sizes: [16, 24, 32, 48, 64, 128, 256]).write(to: dir.appendingPathComponent("oxyterm.ico"))
print("icônes écrites dans \(dir.path)")
