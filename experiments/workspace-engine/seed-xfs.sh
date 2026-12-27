#!/usr/bin/env bash
# Run only inside an empty private lab directory as its non-root owner.
set -euo pipefail
umask 022
rev=03f58a161d3cd92b21ef6e94d07ab741aeb1473f
src=$(realpath "$1")
shift
[[ $# -eq 3 && $UID -ne 0 ]]
test ! -e base
mkdir base inputs
export GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null
[[ $(stat -fc %T .) == xfs ]]
( export GIT_INDEX_FILE=$PWD/bench.index GIT_DIR=$src GIT_WORK_TREE=$PWD/base
 /usr/bin/time -f 'read-tree %e %U %S %M' git read-tree "$rev"
 /usr/bin/time -f 'checkout-index %e %U %S %M' git -c core.symlinks=true checkout-index --all --prefix="$PWD/base/"
 git ls-tree -r -z --name-only "$rev" | tr -cd '\0'|wc -c )
for k in A B C;do
 d=$(realpath "$1")
 shift
 file="$d/packages/util/time/src/duration.ts"
 [[ -f $file && $(realpath "$file") == "$file" ]]
 test "$(git -C "$d" rev-parse HEAD)" = "$rev"
 test "$(git -C "$d" --no-optional-locks diff --no-ext-diff --name-only HEAD)" = packages/util/time/src/duration.ts
 git -C "$d" --no-optional-locks diff --no-ext-diff --no-textconv --binary --full-index HEAD > "inputs/$k.patch"
 cp "$d/packages/util/time/src/duration.ts" "inputs/$k.ts"
done
find base -type l|wc -l;df -h .
mkdir objects
./version-lab init 0 0
