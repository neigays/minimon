#!/bin/sh
# 更新 Docker 部署的 minimon server：先备份数据卷，再重建镜像并重启，最后清理旧备份。
#
#   sh deploy/update-server.sh            # 备份 → 重建 → 重启 → 只保留最近 5 份备份
#   KEEP=10 sh deploy/update-server.sh    # 保留最近 10 份
#   BACKUP_DIR=/path sh deploy/update-server.sh
#   sh deploy/update-server.sh prune      # 只清理旧备份，不动容器
#
# 备份文件：$BACKUP_DIR/minimon-data-<年月日-时分秒>.tar.gz（默认 ~/minimon-backups）。
# 恢复：停掉容器后，把某份备份解包回数据卷：
#   docker run --rm -v <卷名>:/data -v "$BACKUP_DIR":/backup alpine \
#     sh -c 'rm -rf /data/* && tar xzf /backup/<文件名> -C /data'
set -eu

HERE=$(cd "$(dirname "$0")" && pwd)
COMPOSE="$HERE/docker-compose.yml"
CONTAINER=minimon
BACKUP_DIR=${BACKUP_DIR:-$HOME/minimon-backups}
KEEP=${KEEP:-5}

die() { echo "错误：$*" >&2; exit 1; }

case "$KEEP" in
    ''|*[!0-9]*) die "KEEP 必须是正整数（当前：${KEEP}）" ;;
esac
[ "$KEEP" -ge 1 ] || die "KEEP 至少为 1"

# 只保留最近 KEEP 份备份（文件名里的时间戳按字典序即时间序）。
prune() {
    [ -d "$BACKUP_DIR" ] || return 0
    find "$BACKUP_DIR" -maxdepth 1 -type f -name 'minimon-data-*.tar.gz' -exec basename {} \; |
        grep -E '^minimon-data-[0-9]{8}-[0-9]{6}\.tar\.gz$' | sort -r | tail -n +"$((KEEP + 1))" |
        while IFS= read -r f; do
            rm -f "$BACKUP_DIR/$f"
            echo "已删除旧备份 $f"
        done
}

backup() {
    volume=$(docker inspect "$CONTAINER" --format '{{range .Mounts}}{{if eq .Destination "/data"}}{{.Name}}{{end}}{{end}}' 2>/dev/null || true)
    if [ -z "$volume" ]; then
        echo "未找到容器 $CONTAINER 的数据卷（首次部署？），跳过备份"
        return 0
    fi
    mkdir -p "$BACKUP_DIR"
    name="minimon-data-$(date +%Y%m%d-%H%M%S).tar.gz"
    docker run --rm -v "$volume":/data:ro -v "$BACKUP_DIR":/backup alpine \
        tar czf "/backup/$name" -C /data --exclude ./backups . || die "备份失败，未更新"
    [ -s "$BACKUP_DIR/$name" ] || die "备份文件为空，未更新"
    echo "已备份到 $BACKUP_DIR/$name"
}

wait_healthy() {
    i=0
    while [ "$i" -lt 30 ]; do
        s=$(docker inspect "$CONTAINER" --format '{{if .State.Health}}{{.State.Health.Status}}{{else}}{{.State.Status}}{{end}}' 2>/dev/null || echo missing)
        case "$s" in
            healthy|running) echo "server 已启动（${s}）"; return 0 ;;
        esac
        i=$((i + 1))
        sleep 2
    done
    die "server 60 秒内未就绪，查看日志：docker logs ${CONTAINER}（数据备份在 ${BACKUP_DIR}）"
}

case "${1:-}" in
    prune) prune ;;
    '')
        command -v docker >/dev/null 2>&1 || die "未找到 docker"
        backup
        docker compose -f "$COMPOSE" build
        docker compose -f "$COMPOSE" up -d
        wait_healthy
        prune
        ;;
    *) die "未知参数：$1（可用：prune）" ;;
esac
