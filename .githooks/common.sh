hook_init() {
    hook_root=$(git rev-parse --show-toplevel)
    cd "$hook_root"
    hook_git_dir=$(git rev-parse --absolute-git-dir)
    hook_tmp=$(mktemp -d "${TMPDIR:-/tmp}/lrcq-git-hook.XXXXXX")
    trap 'rm -rf -- "$hook_tmp"' EXIT
    trap 'exit 130' INT
    trap 'exit 143' TERM

    hook_target=${CARGO_TARGET_DIR:-"$hook_root/target/git-hooks"}
    case "$hook_target" in
        /*|[A-Za-z]:*) ;;
        *) hook_target="$hook_root/$hook_target" ;;
    esac
}

snapshot_git() {
    GIT_INDEX_FILE="$snapshot_dir/index" git --literal-pathspecs \
        --git-dir="$hook_git_dir" --work-tree="$snapshot_dir/tree" "$@"
}

checkout_snapshot() {
    snapshot_dir="$hook_tmp/$1"
    mkdir -p "$snapshot_dir/tree"
    snapshot_git read-tree "$1"
    snapshot_git checkout-index --all --ignore-skip-worktree-bits --prefix="$snapshot_dir/tree/"
}

cargo_in_snapshot() (
    cd "$snapshot_dir/tree"
    unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_PREFIX
    if [[ "$1" == format ]]; then
        # Older formatter binaries embed the snapshot path they were built in.
        export CARGO_TARGET_DIR="$snapshot_dir/format-target"
    else
        export CARGO_TARGET_DIR="$hook_target"
    fi

    cargo "$@" < /dev/null
)
