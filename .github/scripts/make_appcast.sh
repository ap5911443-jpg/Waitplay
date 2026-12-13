#!/usr/bin/env bash
# Writes appcast-<arch>.xml for one published DMG. Runs in the publishing job: it holds no key, only what the sign job recorded
# (<dmg>.sparkle) and the release notes of the GitHub release.
#
#   make_appcast.sh <dmg> <arch> <version> <tag> <notes-file> <out-dir>
set -euo pipefail
DMG="${1:?}" ARCH="${2:?}" VERSION="${3:?}" TAG="${4:?}" NOTES="${5:?}" OUT="${6:?}"
read -r SIG LEN BUILD < "$DMG.sparkle"
REPO="${GITHUB_REPOSITORY:?GITHUB_REPOSITORY is not set}"
URL="https://github.com/$REPO/releases/download/$TAG/$(basename "$DMG")"
# release notes sit in a CDATA section: a literal end marker inside them would end it early
BODY="$(sed 's/]]>/]]]]><![CDATA[>/g' "$NOTES")"
cat > "$OUT/appcast-$ARCH.xml" <<XML
<?xml version="1.0" encoding="utf-8"?>
<rss version="2.0" xmlns:sparkle="http://www.andymatuschak.org/xml-namespaces/sparkle">
  <channel>
    <title>Vibe Play ($ARCH)</title>
    <item>
      <title>Version $VERSION</title>
      <sparkle:version>$BUILD</sparkle:version>
      <sparkle:shortVersionString>$VERSION</sparkle:shortVersionString>
      <sparkle:minimumSystemVersion>11.0</sparkle:minimumSystemVersion>
      <description sparkle:format="markdown"><![CDATA[$BODY]]></description>
      <enclosure url="$URL" length="$LEN" type="application/x-apple-diskimage" sparkle:edSignature="$SIG"/>
    </item>
  </channel>
</rss>
XML
xmllint --noout "$OUT/appcast-$ARCH.xml" 2>/dev/null || python3 -c "import sys,xml.dom.minidom as m; m.parse(sys.argv[1])" "$OUT/appcast-$ARCH.xml"
echo "wrote appcast-$ARCH.xml for $TAG ($BUILD)"
