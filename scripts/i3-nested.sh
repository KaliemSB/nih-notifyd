#!/bin/sh
# Run i3 inside a nested X server (Xephyr) on :1.
# Needed on WSL2: WSLg's own window manager owns display :0, so i3 cannot start there.
Xephyr :1 -screen "${1:-1600x900}" -resizeable -ac -br -title "i3 (Xephyr :1)" &
xephyr=$!
sleep 1
DISPLAY=:1 i3
kill "$xephyr" 2>/dev/null
