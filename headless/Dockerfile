# rustudio --serve in a container, with the Studio content of one
# pinned Studio build baked in (headless/studio-version): every session runs
# the same thing, and a new Studio build only arrives as a new image.
#
#   docker build -f headless/Dockerfile -t rustudio-headless .
#   docker run -i --rm rustudio-headless          # JSON lines on stdin/stdout
#
# CI builds the binary outside Docker (with Rust's incremental cache) and passes
# --build-arg BIN_FROM=prebuilt with it at dist/rustudio; then the build stage is skipped.
ARG BIN_FROM=build

FROM ubuntu:24.04 AS build
# A failing download in a pipe (curl … | sh) must fail the build, not continue without it.
SHELL ["/bin/bash", "-o", "pipefail", "-c"]
RUN apt-get update && apt-get install -y --no-install-recommends \
        ca-certificates curl build-essential pkg-config cmake \
        libasound2-dev libudev-dev libxkbcommon-dev libwayland-dev libssl-dev \
    && rm -rf /var/lib/apt/lists/*
RUN curl -fsS https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain 1.97.0
ENV PATH=/root/.cargo/bin:$PATH
WORKDIR /src
COPY . .
RUN cargo build --release && cp target/release/rustudio /rustudio

# A binary built beforehand (CI), same Ubuntu release as below so the glibc matches.
FROM scratch AS prebuilt
COPY dist/rustudio /rustudio

FROM ${BIN_FROM} AS bin

FROM ubuntu:24.04 AS runtime
SHELL ["/bin/bash", "-o", "pipefail", "-c"]
RUN apt-get update && apt-get install -y --no-install-recommends \
        ca-certificates libasound2t64 libvulkan1 mesa-vulkan-drivers \
    && rm -rf /var/lib/apt/lists/*
COPY --from=bin /rustudio /usr/local/bin/rustudio
COPY headless/studio-version /opt/rustudio/studio-version
# Read at run time (enums, reflection); rustudio's default is its source folder.
COPY api-dump.json /opt/rustudio/api-dump.json
ENV RUSTUDIO_STUDIO_DOWNLOAD_DIR=/opt/rustudio/studio
# Studio content of the pinned build only; never fetched at run time. The marker is
# "<studio version> <content revision>": the check compares the version.
RUN RUSTUDIO_STUDIO_VERSION=$(head -1 /opt/rustudio/studio-version) \
        rustudio --install-studio-content \
    && test "$(cut -d' ' -f1 /opt/rustudio/studio/.rustudio-studio-version)" = "$(head -1 /opt/rustudio/studio-version)"
ENV RUSTUDIO_NO_STUDIO_FETCH=1 \
    RUSTUDIO_API_DUMP=/opt/rustudio/api-dump.json \
    RUSTUDIO_NO_AUDIO=1 \
    VK_ICD_FILENAMES=/usr/share/vulkan/icd.d/lvp_icd.json
ENTRYPOINT ["rustudio", "--serve"]
