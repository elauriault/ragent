#!/bin/sh
# Stands in for Docker in the tests: runs the "program" as a shell script, without a sandbox.
if [ "$1" = kill ]; then
    touch "/tmp/$2.killed"
    exit
fi
export DOCKER_ARGS="$*"
exec sh
