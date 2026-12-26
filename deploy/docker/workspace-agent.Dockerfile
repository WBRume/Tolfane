FROM rust:1-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY apps/desktop/ apps/desktop/
COPY services/workspace-agent/ services/workspace-agent/
COPY integrations/workspace-joint/shell/ integrations/workspace-joint/shell/
COPY crates/ crates/
COPY contracts/node/ contracts/node/
RUN apt-get update && apt-get install -y --no-install-recommends musl-tools \
    && target="$(uname -m)-unknown-linux-musl" && rustup target add "$target" \
    && CC=musl-gcc cargo build --profile node --locked --target "$target" -p workspace-agent -p joint-bash \
    && install -m755 target/"$target"/node/workspace-agent target/"$target"/node/joint-bash /usr/local/bin/

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends git openssh-client ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --uid 10001 --create-home --shell /usr/sbin/nologin worker \
    && install -m700 -d -o worker -g worker /var/lib/workspace-agent
COPY --from=build /usr/local/bin/workspace-agent /usr/local/bin/joint-bash /usr/local/bin/
USER worker
ENV WORKSPACE_AGENT_BIND=0.0.0.0:8098 WORKSPACE_DATA_ROOT=/var/lib/workspace-agent
EXPOSE 8098
ENTRYPOINT ["/usr/local/bin/workspace-agent"]
