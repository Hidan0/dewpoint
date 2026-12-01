#!/bin/sh
cd "$(dirname "$0")" || exit 1
exec mosquitto -v -c mosquitto.conf
