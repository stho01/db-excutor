# Builds and runs db-xctr on Linux inside tmux for the screenshots. See README.md.
# The real sqls language server, built from source at a pinned release tag (lsp-video.sh).
FROM golang:1 AS sqls
RUN go install github.com/sqls-server/sqls@v0.2.48

FROM rust:1-slim
RUN apt-get update \
    && apt-get install -y --no-install-recommends tmux python3 \
    && rm -rf /var/lib/apt/lists/*
# Not on PATH: the still screenshots stay built-in completion only; lsp-video.sh sets DBXCTR_SQLS.
COPY --from=sqls /go/bin/sqls /opt/sqls/sqls
ENV LANG=C.UTF-8
