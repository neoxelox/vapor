#!/usr/bin/env bash
set -euo pipefail

# Mirrors the source-of-truth files under assets/ into the macOS app's
# SwiftPM resource bundle before every build, test, and package run. The
# mirror is gitignored; edit assets/, never the copies.
ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
LOCALES_SOURCE_DIR="$ROOT_DIR/assets/locales"
MENUBAR_SOURCE_DIR="$ROOT_DIR/assets/macos/menubar"
ICONS_SOURCE_DIR="$ROOT_DIR/assets/icons/phosphor"
RESOURCES_DIR="$ROOT_DIR/apps/macos/Sources/VaporCore/Resources"
LOCALES_TARGET_DIR="$RESOURCES_DIR/locales"

if [[ ! -d "$LOCALES_SOURCE_DIR" ]]; then
  echo "[swift-resources] Missing source locales directory at $LOCALES_SOURCE_DIR"
  exit 1
fi

if ! compgen -G "$LOCALES_SOURCE_DIR/*.json" >/dev/null; then
  echo "[swift-resources] No locale catalogs found at $LOCALES_SOURCE_DIR"
  exit 1
fi

mkdir -p "$LOCALES_TARGET_DIR"
rm -f "$LOCALES_TARGET_DIR"/*.json
cp "$LOCALES_SOURCE_DIR"/*.json "$LOCALES_TARGET_DIR/"
echo "[swift-resources] Synced locale catalogs to $LOCALES_TARGET_DIR"

# The menu bar template images land at the bundle root, not in a
# subdirectory: AppKit's image lookup by name (which pairs the 1x and 2x
# files and marks a *Template image as a template) has no subdirectory
# parameter. There is one pair for each face of the mark: the mark
# alone, then the mark with each state sign. The last two are the parts
# of the face whose sign turns. Only the scales macOS renders are
# shipped.
menubar_images=()
for part in "" Syncing NotRunning NeedsYou SyncingMark Ring; do
  menubar_images+=("VaporMenuBar${part}Template.png" "VaporMenuBar${part}Template@2x.png")
done
for image in "${menubar_images[@]}"; do
  if [[ ! -f "$MENUBAR_SOURCE_DIR/$image" ]]; then
    echo "[swift-resources] Missing menu bar image at $MENUBAR_SOURCE_DIR/$image"
    exit 1
  fi
done

rm -f "$RESOURCES_DIR"/*.png
for image in "${menubar_images[@]}"; do
  cp "$MENUBAR_SOURCE_DIR/$image" "$RESOURCES_DIR/$image"
done
echo "[swift-resources] Synced menu bar images to $RESOURCES_DIR"

# The sculpture of the app icon, and what a provider asks an app to show:
# its logo and the button of its sign-in.
SCULPTURE_SOURCE="$ROOT_DIR/assets/macos/Vapor.icon/Assets/vapor-sculpted.png"
PROVIDER_SOURCE_DIR="$ROOT_DIR/assets/providers/google"
provider_images=(google-drive@2x.png sign-in-with-google-light@2x.png sign-in-with-google-dark@2x.png)
for image in "$SCULPTURE_SOURCE" "${provider_images[@]/#/$PROVIDER_SOURCE_DIR/}"; do
  if [[ ! -f "$image" ]]; then
    echo "[swift-resources] Missing image at $image"
    exit 1
  fi
done
cp "$SCULPTURE_SOURCE" "$RESOURCES_DIR/VaporSculpture.png"
for image in "${provider_images[@]}"; do
  cp "$PROVIDER_SOURCE_DIR/$image" "$RESOURCES_DIR/$image"
done
echo "[swift-resources] Synced the sculpture and the provider images to $RESOURCES_DIR"

# The icons of the interface. SwiftPM puts every resource into one folder,
# so each name says that it is an icon.
if ! compgen -G "$ICONS_SOURCE_DIR/*.svg" >/dev/null; then
  echo "[swift-resources] No icons found at $ICONS_SOURCE_DIR"
  exit 1
fi
rm -f "$RESOURCES_DIR"/icon-*.svg
for icon in "$ICONS_SOURCE_DIR"/*.svg; do
  cp "$icon" "$RESOURCES_DIR/icon-$(basename "$icon")"
done
echo "[swift-resources] Synced the icons to $RESOURCES_DIR"
