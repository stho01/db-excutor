# Builds and runs db-xctr on Linux inside tmux for the screenshots. See README.md.
FROM rust:1-slim
RUN apt-get update \
    && apt-get install -y --no-install-recommends tmux python3 \
    && rm -rf /var/lib/apt/lists/*
ENV LANG=C.UTF-8
