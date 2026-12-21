// swift-tools-version: 6.0

import PackageDescription

let package = Package(
    name: "darwin-tools",
    platforms: [.macOS(.v13)],
    dependencies: [
        // AssetKit 1.0.0 plus actool 27.0 parity fixes: named colors in every Xcode color space
        // (FINDINGS.md 24, 27), per-size icon renditions (26), actool's BOM layout and
        // single-size icon form (37), the Liquid Glass pre-render of Icon Composer icons, HEIC images,
        // alternate app icons, gray and opacity encoding, Display P3 wide-gamut renditions, and actool's
        // BITMAPKEYS descriptors as value masks, the exact TVL row stride, and symbol templates with relative
        // paths, arcs and weight layers (FINDINGS.md, "Assets.car files that Apple's assetutil rejects"). The
        // macosx platform compiles with macOS 26's 13-attribute
        // rendition-key schema so AppKit resolves symbols and images (60).
        // Icon Composer automatic-gradient background fills as actool 27.2 (AssetKit PR #6).
        // tvOS .brandassets: layered App Icon image stacks (flattened and radiosity images,
        // App Store icon) and Top Shelf images, as actool 27.2 (x86sim/AssetKit
        // omarchy/tvos-brandassets, on top of the revision above).
        // actool 27.2 parity on the x86Sim corpus (x86sim branch): paged FACETKEYS, unique identifiers, layout
        // direction, template intent on PNG / SVG, light and high-contrast appearances, Icon Composer gray / gradient
        // axis / named groups, platform screen scales, Sketch-style symbol templates.
        // tvOS image stacks with JPEG/HEIC layers get their flattened image (PineBoard aborts without one), standalone
        // .imagestacks compile under their own names.
        // A JPEG under a .png name is drawn as a bitmap (Productivity Pro), as actool 27.2.
        // Icon Composer layers named by image-name-specializations (Delta's alternate icon), as actool 27.2.
        // A symbol template's layer scale (`translate(x y) scale(4.6)`) applied, as actool 27.3 (x86sim/AssetKit#2).
        // Icon Composer as actool 27.3: the icon stack sized by its groups, a dark layer that keeps its color on a dark
        // background, with the icon's own dark fill or with a fill of its own that is not light, and extended-srgb /
        // extended-gray colors (x86sim/AssetKit#3-#7).
        // An Icon Composer bitmap layer without a fill keeps its pixels in dark, and a gray one is stored as GA8,
        // as actool 27.3 (x86sim/AssetKit#8).
        // Icon Composer as actool 27.3: fill-specializations and preset fills in dark, "appearance" entries, automatic
        // gradients, a layer's image and glass per appearance, a color's lightness as written, a group's defaults per
        // appearance, SVG layers that are light, and the flat icon's color, shading and geometry (x86sim/AssetKit#9-#19).
        .package(url: "https://github.com/x86sim/AssetKit", revision: "89c669a98f4326f85ae054f721f72e7b29754ba0"),
        .package(url: "https://github.com/tayloraswift/swift-png", from: "4.5.0"),
    ],
    targets: [
        .target(
            name: "DarwinAssets",
            dependencies: [
                .product(name: "AssetKit", package: "AssetKit"),
                .product(name: "PNG", package: "swift-png"),
            ]
        ),
        // Linux stand-in for Apple's actool: Swift Build (Xcode projects, xtool packages) and ship.sh.
        .executableTarget(name: "actool", dependencies: ["DarwinAssets", .product(name: "AssetKit", package: "AssetKit")]),
    ]
)
