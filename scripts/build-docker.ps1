# 构建 Tierbend Docker 镜像（产物为本机镜像，默认 tag frontier-tools/tierbend:latest）
param(
    [string]$Tag = "frontier-tools/tierbend:latest"
)
$ErrorActionPreference = "Stop"
Set-Location (Split-Path -Parent $PSScriptRoot)
docker build -t $Tag .
Write-Host "Done: $Tag"
