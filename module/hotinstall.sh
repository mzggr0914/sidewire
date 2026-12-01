#!/system/bin/sh
MODDIR=${0%/*}
exec "$MODDIR/bin/sidewirectl" _restart --hot-install
