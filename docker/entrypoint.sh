#!/bin/sh
set -eu

DATA_DIR="${TIERBEND_DATA_DIR:-/data}"
CONFIG_PATH="${TIERBEND_CONFIG_PATH:-$DATA_DIR/config.yaml}"

mkdir -p "${DATA_DIR}"
if [ ! -f "${CONFIG_PATH}" ]; then
  cp /app/config.default.yaml "${CONFIG_PATH}"
fi

# 数据目录通常由宿主挂载而来，尽量保证运行用户可读写
chown -R tierbend:tierbend "${DATA_DIR}" 2>/dev/null || true

exec gosu tierbend /app/tierbend "$@"
