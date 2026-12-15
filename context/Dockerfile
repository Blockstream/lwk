FROM rust:1.91.0-trixie

RUN apt update -qq
RUN apt upgrade --no-install-recommends -yqq

# libxml2-utils for xmllint
# libudev-dev for jade serial
# clang for wasm
# chromium-driver for wasm tests
# libsodium23 for CLN tests
# Other libraries are runtime and development dependencies of Swift.
RUN apt install -y --no-install-recommends \
    libudev-dev \
    libxml2-utils \
    clang \
    libclang-dev \
    chromium-driver \
    libsodium23 \
    binutils-gold \
    libicu-dev \
    libcurl4-openssl-dev \
    libedit-dev \
    libsqlite3-dev \
    libncurses-dev \
    libpython3-dev \
    libxml2-dev \
    pkg-config \
    uuid-dev \
    tzdata \
    gcc \
    libstdc++-14-dev

ENV DOTNET_ROOT=/usr/share/dotnet
ENV PATH="${PATH}:${DOTNET_ROOT}"

RUN curl -fsSL https://dot.net/v1/dotnet-install.sh | bash -s -- --channel 10.0 --install-dir /usr/share/dotnet \
    && ln -s /usr/share/dotnet/dotnet /usr/local/bin/dotnet

RUN rustup component add rustfmt
RUN rustup component add clippy
RUN rustup component add llvm-tools-preview
RUN rustup target add wasm32-unknown-unknown
RUN rustup target add x86_64-pc-windows-msvc
RUN rustup install nightly # for docs building

RUN cargo install cargo-audit@0.22.0 --locked
RUN cargo install cargo-nextest@0.9.100 --locked
RUN cargo install cargo-hack@0.6.46 --locked
RUN cargo install grcov@0.10.5 --locked
RUN cargo install just@1.53.0 --locked
RUN cargo install cargo-xwin@0.23.1 --locked

# we don't need this, but it downloads and cache most of our dependency tree
RUN cargo install lwk_cli --locked

COPY download_bins.sh /download_bins.sh
RUN ./download_bins.sh

# waterfalls is built from source because there are no release binaries for recent commits
ARG WATERFALLS_REV=b2b31351f5915eec13441592a66080889bfe0c5c
RUN GIT_COMMIT_HASH=${WATERFALLS_REV} cargo install waterfalls --git https://github.com/blockstream/waterfalls --rev ${WATERFALLS_REV} --locked --root /waterfalls \
    && mv /waterfalls/bin/waterfalls /bin/waterfalls_$(echo ${WATERFALLS_REV} | cut -c1-7) \
    && rm -rf /waterfalls

# update the installation script with curl -fsSL https://get.docker.com -o get-docker.sh
COPY get-docker.sh /get-docker.sh
RUN sh ./get-docker.sh

RUN cargo install --locked uniffi-bindgen-cs --git https://github.com/NordSecurity/uniffi-bindgen-cs --tag v0.11.1+v0.31.0

# Install Node.js LTS using official binaries
RUN curl -fsSL https://nodejs.org/dist/v20.18.0/node-v20.18.0-linux-x64.tar.xz | tar -xJ -C /usr/local --strip-components=1

RUN cargo install --locked uniffi-bindgen-cpp --git https://github.com/NordSecurity/uniffi-bindgen-cpp --tag v0.10.0+v0.31.0

# Install Go
RUN wget -qO- https://go.dev/dl/go1.24.3.linux-amd64.tar.gz | tar -C /usr/local -xz && ln -s /usr/local/go/bin/go /usr/local/bin/go

RUN cargo install --locked uniffi-bindgen-go --git https://github.com/NordSecurity/uniffi-bindgen-go --tag v0.7.1+v0.31.0
