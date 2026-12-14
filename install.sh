set -eu

install_thinkingcode() {
    repo=altugcetin/thinkingcode
    case "$(uname -s)-$(uname -m)" in
        Linux-x86_64) asset=thinkingcode-linux-x86_64 ;;
        Darwin-arm64) asset=thinkingcode-macos-aarch64 ;;
        Darwin-x86_64) asset=thinkingcode-macos-x86_64 ;;
        *)
            echo "No prebuilt binary for $(uname -s) $(uname -m), build from source instead." >&2
            return 1
            ;;
    esac
    dir=${THINKINGCODE_BIN:-"$HOME/.local/bin"}
    mkdir -p "$dir"
    tmp=$(mktemp -d "$dir/.thinkingcode.XXXXXX")
    trap 'rm -rf "$tmp"' EXIT
    if command -v gh > /dev/null 2>&1 && gh auth token > /dev/null 2>&1; then
        gh release download --repo "$repo" --pattern "$asset" --dir "$tmp"
    else
        curl --proto '=https' -fsSL "https://github.com/$repo/releases/latest/download/$asset" -o "$tmp/$asset"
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
