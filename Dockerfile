# syntax=docker/dockerfile:1@sha256:572cebbc2b15e6f84c077742952674889cb63cd5e9b80abdffcbe587b6f19183

# ---- the images that everything is built with, pinned to what has been tested ----
FROM alpine:3.25@sha256:deacde40308b959536d03736c06b3d40e090189155a25fe244ec5c606cf9dc2e AS alpine
FROM rust:1.100-alpine3.25@sha256:1906bb6dd3d6de828a5b0707f06fb35c1f1de4e79c3bceb0193df54e7caa6d32 AS rust
FROM --platform=$BUILDPLATFORM node:26-alpine3.25@sha256:5f34ae846dc28d3666d2929d94301a3cf79ca946c36f467525ee869dfb171e33 AS node

# ---- the web interface, a static bundle ----
FROM node AS web
WORKDIR /src
COPY web/package.json web/package-lock.json ./
RUN npm ci --no-audit --no-fund
COPY web/ ./
RUN npm run build && mkdir -p /out/licenses && mv dist/licenses.md /out/licenses/web.md \
 && cp node_modules/@fontsource-variable/onest/LICENSE /out/licenses/onest.txt \
 && find dist -type f \( -name '*.js' -o -name '*.css' -o -name '*.html' -o -name '*.svg' \) -exec gzip -9 -k {} +

# ---- ffmpeg and ffprobe with nothing but audio decoding and text subtitles ----
# H.264 is the exception: without its decoder ffprobe gets the start times of such files wrong. The raw video formats
# are there to recognize the streams in MPEG files.
FROM scratch AS ffmpeg-source
ADD --checksum=sha256:ca9648b3add91f598ae8fecdddc18d8e58adc210efff22fd14a3ed39664aa7da \
    https://ffmpeg.org/releases/ffmpeg-9.0.3.tar.xz /
FROM alpine AS ffmpeg
RUN apk add --no-cache build-base nasm zlib-dev
WORKDIR /src
COPY --from=ffmpeg-source / ./
RUN tar -xJf ffmpeg-9.0.3.tar.xz --strip-components=1 \
 && ./configure --prefix=/out --enable-shared --disable-static --enable-zlib \
      --disable-everything --disable-autodetect --disable-doc --disable-debug --disable-network --disable-ffplay \
      --disable-avdevice --disable-swscale \
      --enable-protocol=file,pipe \
      --enable-demuxer=aac,ac3,asf,avi,dts,eac3,flac,flv,h264,hevc,loas,m4v,matroska,mov,mp3,mpegps,mpegts,mpegvideo,ogg,truehd,wav,ass,srt,webvtt \
      --enable-parser=aac,aac_latm,ac3,av1,dca,flac,h264,hevc,mlp,mpeg4video,mpegaudio,mpegvideo,opus,vc1,vorbis,vp8,vp9 \
      --enable-decoder=aac,aac_latm,ac3,alac,dca,eac3,flac,h264,mlp,mp1,mp2,mp3,opus,truehd,vorbis,wmalossless,wmapro,wmav1,wmav2,pcm_alaw,pcm_bluray,pcm_dvd,pcm_f32le,pcm_f64le,pcm_mulaw,pcm_s16be,pcm_s16le,pcm_s24be,pcm_s24le,pcm_s32le,pcm_u8,adpcm_ima_wav,adpcm_ms,ass,ssa,srt,subrip,text,movtext,webvtt \
      --enable-encoder=pcm_s16le,srt,subrip \
      --enable-muxer=pcm_s16le,srt \
      --enable-filter=aresample \
 && make -j"$(nproc)" && make install && rm -r /out/lib/*.so /out/lib/pkgconfig \
 && mkdir /out/licenses && cp COPYING.LGPLv2.1 /out/licenses/ffmpeg.txt && rm -r /src/*

# ---- alass ----
FROM rust AS alass
RUN apk add --no-cache musl-dev
RUN cargo install alass-cli --version 2.0.0 --locked --root /out --config profile.release.strip=true \
      --config profile.release.lto=true --config profile.release.codegen-units=1 \
 && mkdir /out/licenses
COPY licenses.sh /
RUN /licenses.sh "$(echo "$CARGO_HOME"/registry/src/*/alass-cli-2.0.0/Cargo.toml)" > /out/licenses/alass-crates.txt
ADD --chmod=644 --checksum=sha256:8ceb4b9ee5adedde47b31e975c1d90c73ad27b6b165a1dcd80c7c545eb65b903 \
    https://raw.githubusercontent.com/kaegi/alass/c438ff6344b24319e6804ed42cceb606d63961ea/LICENSE /out/licenses/alass.txt

# ---- the transcriber: whisper.cpp, with code for many kinds of processors, the best of which is picked at run time ----
FROM alpine AS transcriber
RUN apk add --no-cache build-base cmake git linux-headers samurai
RUN git init -q /whisper && cd /whisper \
 && git fetch -q --depth 1 https://github.com/ggml-org/whisper.cpp 96ec4d9823e9d0211944172da35f9f29134af990 \
 && git checkout -q FETCH_HEAD
COPY transcriber/ /src/
RUN git -C /whisper apply /src/encoder.patch /src/variants.patch \
 && cmake -S /src -B /build -G Ninja -DWHISPER_SOURCE=/whisper -DCMAKE_BUILD_TYPE=Release \
      -DBUILD_SHARED_LIBS=ON -DGGML_BACKEND_DL=ON -DGGML_CPU_ALL_VARIANTS=ON -DGGML_NATIVE=OFF -DGGML_OPENMP=OFF \
      -DCMAKE_RUNTIME_OUTPUT_DIRECTORY=/build/bin -DCMAKE_LIBRARY_OUTPUT_DIRECTORY=/build/bin \
      -DCMAKE_BUILD_RPATH_USE_ORIGIN=ON -DCMAKE_INSTALL_RPATH='$ORIGIN' -DCMAKE_BUILD_WITH_INSTALL_RPATH=ON \
 && cmake --build /build \
 && mkdir -p /out/bin /out/licenses /out/models \
 && cp -P /build/bin/transcriber /build/bin/*.so* /out/bin/ && strip /out/bin/transcriber /out/bin/*.so* \
 && cp /whisper/LICENSE /out/licenses/whisper.cpp.txt && rm -r /build
ADD --chmod=644 --checksum=sha256:2aa269b785eeb53a82983a20501ddf7c1d9c48e33ab63a41391ac6c9f7fb6987 \
    https://huggingface.co/ggml-org/whisper-vad/resolve/9ffd54a1e1ee413ddf265af9913beaf518d1639b/ggml-silero-v6.2.0.bin \
    /out/models/silero-vad.bin
ADD --chmod=644 --checksum=sha256:2e63e9a38b6e8fc0c7bc37ce174caca1862870856c6daf5697cfb785e925520b \
    https://raw.githubusercontent.com/snakers4/silero-vad/be95df9152c0d7618fa1edfeb296fc3dae32376f/LICENSE \
    /out/licenses/silero-vad.txt

# ---- the server ----
# The dependencies alone first, so that they stay cached until one of them changes. For them, the version is always 0.
FROM alpine AS manifest
WORKDIR /src
COPY server/Cargo.toml server/Cargo.lock ./
RUN sed -i 's/^version = ".*"$/version = "0.0.0"/' Cargo.toml \
 && sed -i '/^name = "alass-dashboard"$/{n;s/".*"/"0.0.0"/;}' Cargo.lock
FROM rust AS server
RUN apk add --no-cache musl-dev
WORKDIR /src
COPY --from=manifest /src/ ./
COPY server/.cargo/ .cargo/
RUN mkdir src tests && echo 'fn main() {}' > src/main.rs && touch src/lib.rs tests/sync.rs && cargo build --release --locked
COPY licenses.sh /
RUN mkdir -p /out/licenses && /licenses.sh Cargo.toml > /out/licenses/server-crates.txt
COPY server/Cargo.toml server/Cargo.lock ./
COPY server/src/ src/
RUN touch src/main.rs src/lib.rs && cargo build --release --locked

# ---- the source of alass and ffmpeg, which their licences ask for: docker build --target source -o source . ----
FROM rust AS alass-source
ADD --checksum=sha256:bd07906551bf0feae78f1d6a03d2c880bab8dded23f62949647a149a05e95ee8 \
    https://static.crates.io/crates/alass-cli/alass-cli-2.0.0.crate /
WORKDIR /alass-cli-2.0.0
RUN tar -xzf /alass-cli-2.0.0.crate -C / && mkdir .cargo && cargo vendor --locked > .cargo/config.toml \
 && tar -C / -czf /alass-cli-2.0.0-source.tar.gz alass-cli-2.0.0
FROM scratch AS source
COPY --from=alass-source /alass-cli-2.0.0-source.tar.gz /
COPY --from=ffmpeg-source / /

# ---- what is needed of Alpine Linux: a shell and three libraries, but no package manager ----
# The links to busybox are made by hand, as its own script doesn't run while another platform is emulated.
FROM alpine AS root
WORKDIR /out
RUN mkdir -p etc root sbin tmp usr/bin usr/sbin && chmod 700 root && chmod 1777 tmp && cp -r /etc/apk etc/ \
 && apk add --no-cache --no-scripts --initdb -p /out \
      alpine-baselayout-data alpine-release busybox busybox-binsh libstdc++ zlib \
 && xargs -n 1 ln -sf /bin/busybox < etc/busybox-paths.d/busybox \
 && rm -r etc/apk usr/share/apk var/log/apk.log

FROM scratch AS licenses
COPY LICENSE THIRD-PARTY.md /
COPY --from=web /out/licenses/ /
COPY --from=ffmpeg /out/licenses/ /
COPY --from=alass /out/licenses/ /
COPY --from=transcriber /out/licenses/ /
COPY --from=server /out/licenses/ /

# ---- everything together ----
FROM scratch
COPY --from=root /out/ /
ENV PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
COPY --from=licenses / /usr/share/licenses/alass-dashboard/
COPY --from=ffmpeg /out/bin/ffmpeg /out/bin/ffprobe /usr/local/bin/
COPY --from=ffmpeg /out/lib/ /usr/local/lib/
COPY --from=alass /out/bin/alass-cli /usr/local/bin/alass
COPY --from=transcriber /out/models/ /app/models/
COPY --from=transcriber /out/bin/ /app/transcriber/
COPY --from=web /src/dist/ /app/web/
COPY --from=server /src/target/release/alass-dashboard /usr/local/bin/

ENV TRANSCRIBER=/app/transcriber/transcriber
VOLUME /config
EXPOSE 8899
HEALTHCHECK --interval=1m --timeout=5s --start-period=30s --start-interval=2s CMD ["alass-dashboard", "health"]
# starts as root to hand /config over to PUID:PGID, then runs as that user
CMD ["alass-dashboard"]

ARG VERSION=
LABEL org.opencontainers.image.title="alass-dashboard" \
      org.opencontainers.image.description="Re-times Bazarr subtitles to the speech in the video, with a web dashboard" \
      org.opencontainers.image.source="https://github.com/flikzzio/alass-dashboard" \
      org.opencontainers.image.licenses="MIT AND GPL-3.0-only AND LGPL-2.1-or-later" \
      org.opencontainers.image.version="${VERSION#v}"
