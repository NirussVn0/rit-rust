#!/bin/sh
# Use a fresh private directory; print its location and leave it for inspection.
set -eu
umask 077
demo=$(mktemp -d)
printf 'Preview directory: %s\n' "$demo"
cd "$demo"
rit init author
printf 'hello\n' > author/hello.txt
rit -C author add hello.txt
rit -C author commit -m 'First snapshot' --name Demo --email demo@example.invalid
rit -C author branch topic
rit init --bare origin.git
rit -C author push --branch refs/heads/topic --to refs/heads/review --expect-tip absent "$demo/origin.git"
rit clone --branch refs/heads/review origin.git reader
rit -C reader fetch "$demo/origin.git" --branch refs/heads/review --tracking-ref refs/remotes/demo/review
rit -C reader pull-plan "$demo/origin.git" --branch refs/heads/review --local refs/heads/review --tracking refs/remotes/demo/review
mkdir managed control
rithost --root managed policy --database control/db.sqlite org demo
rithost --root managed managed --database control/db.sqlite init
# New empty database: first org and repository IDs are 1.
rithost --root managed managed --database control/db.sqlite create --org 1 demo
rithost --root managed managed --database control/db.sqlite inspect 1
