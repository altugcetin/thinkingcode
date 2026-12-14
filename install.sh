set -eu

install_thinkingcode() {
    repo=altugcetin/thinkingcode
    case "$(uname -s)-$(uname -m)" in
        Linux-x86_64) asset=thinkingcode-linux-x86_64 ;;
        Darwin-arm64) asset=thinkingcode-macos-aarch64 ;;
        Darwin-x86_64) asset=thinkingcode-macos-x86_64 ;;
        *)
            echo "No prebuilt binary for $(uname -s) $(uname -m), install from git instead." >&2
            return 1
            ;;
    esac
    dir=${THINKINGCODE_BIN:-"$HOME/.local/bin"}
    mkdir -p "$dir"
    tmp=$(mktemp -d "$dir/.thinkingcode.XXXXXX")
    trap 'rm -rf "$tmp"' EXIT
    url="https://github.com/$repo/releases/latest/download/$asset"
    if ! curl --proto '=https' -fsL "$url" -o "$tmp/$asset"; then
        if ! command -v gh > /dev/null 2>&1 || ! gh release download --repo "$repo" --pattern "$asset" --dir "$tmp" --clobber; then
            echo "Could not download $url" >&2
            return 1
        fi
    fi
    chmod 755 "$tmp/$asset"
    version=$("$tmp/$asset" --version)
    mv -f "$tmp/$asset" "$dir/thinkingcode"
    echo "Installed $version to $dir/thinkingcode"
    case ":$PATH:" in
        *":$dir:"*) ;;
        *) echo "Add it to your PATH: export PATH=\"$dir:\$PATH\"" ;;
    esac
}

install_thinkingcode
