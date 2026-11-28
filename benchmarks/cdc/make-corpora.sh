#!/usr/bin/env bash
# Generates the CDC benchmark corpora: pairs NAME.v1 / NAME.v2 of files a
# client would upload twice (the second time with JTP delta transfer).
#
#   benchmarks/cdc/make-corpora.sh [OUT_DIR]      (default target/cdc-corpora)
#
# Everything is generated deterministically from fixed seeds and from this
# repository's history, so the corpora are the same on every machine
# (except the media files, whose bytes depend on the FFmpeg
# version; their edits are the same). Needs python3, git and ffmpeg.
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
repo="$(cd "$here/../.." && pwd)"
out="${1:-$repo/target/cdc-corpora}"
mkdir -p "$out"
gen=(python3 -I "$here/gen.py")

echo "text documents with scattered edits"
"${gen[@]}" text "$out/text-edits"

echo "append-only log"
"${gen[@]}" log "$out/log-append"

echo "random data with inserts and deletes"
"${gen[@]}" random "$out/random-edits"

echo "SQLite database with page updates"
"${gen[@]}" sqlite "$out/sqlite-pages"

echo "source tarballs (two revisions of this repository)"
# Fixed commits so the corpus does not change as the repository grows.
old=94ff684 new=fe7fad4
if git -C "$repo" cat-file -e "$old^{commit}" 2>/dev/null &&
    git -C "$repo" cat-file -e "$new^{commit}" 2>/dev/null; then
    git -C "$repo" archive --format=tar "$old" >"$out/source-tar.v1"
    git -C "$repo" archive --format=tar "$new" >"$out/source-tar.v2"
else
    echo "  skipped: commits $old/$new not in this clone"
fi

echo "video with a metadata edit (FFmpeg, stream copy)"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
ffmpeg -loglevel error -y -f lavfi -i "testsrc2=size=1280x720:rate=30:duration=20" \
    -f lavfi -i "sine=frequency=440:duration=20" \
    -vf "noise=alls=12:allf=t" -c:v libx264 -preset veryfast -crf 23 -c:a aac \
    -metadata title="Lecture 1" "$tmp/video.mp4"
cp "$tmp/video.mp4" "$out/video-metadata.v1"
ffmpeg -loglevel error -y -i "$tmp/video.mp4" -map 0 -c copy \
    -metadata title="Lecture 1 (edited)" -metadata comment="chapter marks added" \
    -f mp4 "$out/video-metadata.v2"
# The same edit, written for streaming (moov atom moved to the front).
cp "$tmp/video.mp4" "$out/video-faststart.v1"
ffmpeg -loglevel error -y -i "$tmp/video.mp4" -map 0 -c copy \
    -metadata title="Lecture 1 (edited)" -movflags +faststart \
    -f mp4 "$out/video-faststart.v2"

echo "photo with an EXIF-style header edit (segment insertion)"
ffmpeg -loglevel error -y -f lavfi -i "testsrc2=size=6000x4000" \
    -vf "noise=alls=25:allf=u" -frames:v 1 -q:v 2 "$tmp/photo.jpg"
cp "$tmp/photo.jpg" "$out/photo-exif.v1"
"${gen[@]}" jpeg-comment "$tmp/photo.jpg" "$out/photo-exif.v2"

ls -l "$out"
