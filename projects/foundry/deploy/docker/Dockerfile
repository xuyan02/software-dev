# Build from the repository root: the workspace spans projects/*/crates and
# projects/*/services.
FROM rust:1.93.1-slim-bookworm AS builder
WORKDIR /src
COPY Cargo.toml Cargo.lock rust-toolchain.toml ./
# The workspace cargo config is versioned (the `xtask` alias);
# without this COPY the builder failed before compiling anything.
COPY .cargo ./.cargo
# Every workspace member has to be in the build context: cargo loads the whole
# root manifest (members listed in Cargo.toml) before compiling anything, and
# fails with "failed to load manifest for workspace member" if one directory is
# missing. `projects/data-core`, `projects/template-core` and
# `shared/templates/rust-service` are members too.
COPY projects/arche ./projects/arche
COPY projects/graph-lang ./projects/graph-lang
COPY projects/foundry ./projects/foundry
COPY projects/data-core ./projects/data-core
COPY projects/template-core ./projects/template-core
COPY shared ./shared
# The control plane starts `foundry-agentd` from its own directory, so both
# binaries have to be in the runtime image (README "本地启动").
RUN cargo build --release -p foundry-control-plane -p foundry-agentd -p arche

# The workflow editor is a separate SPA; its dist/ is not part of cargo.
FROM node:22-bookworm-slim AS editor
WORKDIR /src/web/workflow-editor
COPY projects/foundry/web/workflow-editor/package.json \
     projects/foundry/web/workflow-editor/package-lock.json ./
RUN npm ci
COPY projects/foundry/web/workflow-editor/ ./
RUN npm run build

# Runtime
FROM debian:bookworm-slim
# The control plane starts agentd, which starts a capsule per agent: the runtime
# image therefore needs the capsule driver and the tools the capsule setup uses.
# Without them `create_shell` fails with "podman not found" and no agent can run.
RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        ca-certificates \
        fuse-overlayfs \
        git \
        openssh-client \
        podman \
        slirp4netns \
        uidmap \
    && rm -rf /var/lib/apt/lists/*
RUN useradd --system --uid 10001 --create-home foundry
# Rootless podman needs more than the binary: `uidmap` provides newuidmap/newgidmap,
# `slirp4netns` the rootless network, `fuse-overlayfs` the rootless storage driver
# (`linux-capsule/install.sh` installs the same three on a host), and it cannot create
# a user namespace without a subordinate id range - `useradd` does not add one, while
# `install.sh` writes exactly these two lines. Without them every `podman run` inside
# this container fails with "cannot create user namespace" or "cannot find newuidmap".
RUN printf 'foundry:100000:65536\n' >> /etc/subuid \
    && printf 'foundry:100000:65536\n' >> /etc/subgid
COPY --from=builder /src/target/release/foundry-control-plane /usr/local/bin/foundry-control-plane
COPY --from=builder /src/target/release/foundry-agentd /usr/local/bin/foundry-agentd
# The shell image every `shell = true` agent runs is built from this binary, so
# the agent and the control plane always speak the same Arche CLI.
COPY --from=builder /src/target/release/arche /usr/local/bin/arche
COPY projects/foundry/deploy/docker/capsule-setup.sh /usr/local/bin/foundry-capsule-setup
COPY --from=editor /src/web/workflow-editor/dist /usr/local/share/foundry-editor
COPY projects/foundry/workflows /usr/local/share/foundry-workflows
# The agent graphs and the role prompts they attach with `system` both live
# under `agents/` (`agents/prompts/control-plane/<role>/system.md`), and the
# paths are relative to the graph file, so this one COPY is enough: no second
# prompt directory has to be kept in step with it.
COPY projects/foundry/agents /usr/local/share/foundry-agents
# Both binaries read `~/.foundry/foundry.toml`; the compose file mounts a volume
# here so the Arche repositories, agent workspaces and the credential master key
# survive a container rebuild.
USER foundry
EXPOSE 8080
ENV FOUNDRY_ADDR=0.0.0.0:8080 \
    FOUNDRY_EDITOR_DIR=/usr/local/share/foundry-editor \
    FOUNDRY_WORKFLOW_DIR=/usr/local/share/foundry-workflows \
    FOUNDRY_AGENT_DIR=/usr/local/share/foundry-agents \
    RUST_LOG=foundry=info,tower_http=info
ENTRYPOINT ["foundry-control-plane"]
