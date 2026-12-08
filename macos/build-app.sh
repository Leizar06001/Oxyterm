#!/bin/bash
# Compile Oxyterm pour macOS et l'empaquette :
#   target/release/Oxyterm.app                          (l'application)
#   target/release/Oxyterm-<version>-macos-<arch>.dmg   (image disque à distribuer)
#   target/release/Oxyterm-macos-<arch>.zip             (pour la mise à jour intégrée)
#
# Usage : ./macos/build-app.sh
# Signature « ad hoc » (sans compte développeur Apple) : au premier lancement
# d'une copie téléchargée, macOS demande de confirmer l'ouverture.
set -euo pipefail

cd "$(dirname "$0")/.."

# Version minimale de macOS visée (aussi pour OpenSSL, compilé avec le programme).
export MACOSX_DEPLOYMENT_TARGET="${MACOSX_DEPLOYMENT_TARGET:-11.0}"

cargo build --release

version=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -n 1)
arch=$(uname -m)
out=target/release
app="$out/Oxyterm.app"

rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp "$out/oxyterm" "$app/Contents/MacOS/oxyterm"

# Icône : assets/icon-macos.png (dessinée par assets/make-icon.swift) aux
# tailles attendues par macOS.
iconset_dir=$(mktemp -d)
iconset="$iconset_dir/oxyterm.iconset"
mkdir "$iconset"
for s in 16 32 128 256 512; do
    sips -z "$s" "$s" assets/icon-macos.png --out "$iconset/icon_${s}x${s}.png" >/dev/null
    sips -z $((s * 2)) $((s * 2)) assets/icon-macos.png --out "$iconset/icon_${s}x${s}@2x.png" >/dev/null
done
iconutil -c icns "$iconset" -o "$app/Contents/Resources/oxyterm.icns"
rm -rf "$iconset_dir"

cat > "$app/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>CFBundleDevelopmentRegion</key>
	<string>fr</string>
	<key>CFBundleExecutable</key>
	<string>oxyterm</string>
	<key>CFBundleIconFile</key>
	<string>oxyterm.icns</string>
	<key>CFBundleIdentifier</key>
	<string>io.github.leizar06001.oxyterm</string>
	<key>CFBundleInfoDictionaryVersion</key>
	<string>6.0</string>
	<key>CFBundleName</key>
	<string>Oxyterm</string>
	<key>CFBundleDisplayName</key>
	<string>Oxyterm</string>
	<key>CFBundlePackageType</key>
	<string>APPL</string>
	<key>CFBundleShortVersionString</key>
	<string>${version}</string>
	<key>CFBundleVersion</key>
	<string>${version}</string>
	<key>LSApplicationCategoryType</key>
	<string>public.app-category.developer-tools</string>
	<key>LSMinimumSystemVersion</key>
	<string>${MACOSX_DEPLOYMENT_TARGET}</string>
	<key>NSHighResolutionCapable</key>
	<true/>
	<key>NSSupportsAutomaticGraphicsSwitching</key>
	<true/>
	<key>NSLocalNetworkUsageDescription</key>
	<string>Oxyterm se connecte aux serveurs SSH de votre réseau local.</string>
	<key>NSHumanReadableCopyright</key>
	<string>Logiciel libre sous licence GPL-3.0 ou ultérieure.</string>
</dict>
</plist>
EOF
plutil -lint "$app/Contents/Info.plist" >/dev/null

# Signature ad hoc de l'ensemble (lie Info.plist à l'exécutable).
codesign --force --sign - "$app"
codesign --verify --strict "$app"

# Archive lue par la mise à jour intégrée (src/update.rs) : ditto garde les
# droits, les liens et la signature.
zip="$out/Oxyterm-macos-${arch}.zip"
rm -f "$zip"
ditto -c -k --norsrc --noextattr --noacl --keepParent "$app" "$zip"

# Image disque : l'application et un raccourci vers /Applications.
dmg="$out/Oxyterm-${version}-macos-${arch}.dmg"
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
cp -R "$app" "$stage/"
ln -s /Applications "$stage/Applications"
rm -f "$dmg"
# hdiutil échoue parfois (« Resource busy ») sur les machines de CI : on réessaie.
for attempt in 1 2 3; do
    if hdiutil create -quiet -volname Oxyterm -srcfolder "$stage" -ov -format UDZO "$dmg"; then
        break
    fi
    [ "$attempt" = 3 ] && exit 1
    sleep 5
done

echo "Application : $app"
echo "Image disque : $dmg"
echo "Archive (mise à jour) : $zip"
