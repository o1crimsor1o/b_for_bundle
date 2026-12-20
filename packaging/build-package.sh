#!/bin/sh
# Builds one Linux package from the committed HEAD: `make deb`, `make rpm` and `make aur` run this.
# The build runs in a clean copy under dist/build/<kind>, so uncommitted changes are left out and the checkout is not
# touched. The package is left in dist/.
#
# The Makefile passes PACKAGE, VERSION (the app's own version), RPM_SPEC, PKGBUILD and FETCH (the command that
# downloads the locked dependencies first, because the deb and rpm builds run offline). DEBUILD_ARGS, RPMBUILD_ARGS
# and MAKEPKG_ARGS add arguments to each builder.
set -eu

usage="usage: $0 deb|rpm|aur"
kind=${1:?$usage}
: "${PACKAGE:?}" "${VERSION:?}" "${RPM_SPEC:?}" "${PKGBUILD:?}" "${FETCH:?}"
root=$(pwd)
dist=$root/dist
work=$dist/build/$kind

need() {
    command -v "$1" >/dev/null 2>&1 || { echo "$1 not found. $2" >&2; exit 1; }
}

same_version() {
    [ "$1" = "$VERSION" ] || { echo "$2 is at version '$1' but the app is at $VERSION. Update $2 first." >&2; exit 1; }
}

need git "Install git."
git diff --quiet HEAD -- || echo "Uncommitted changes are left out: building HEAD ($(git rev-parse --short HEAD))." >&2
rm -rf "$work"
mkdir -p "$work"

case $kind in
deb)
    need debuild "Install devscripts, debhelper and build-essential."
    same_version "$(sed -n '1s/^[^(]*(\([^)+~]*\).*/\1/p' debian/changelog)" debian/changelog
    sh -c "$FETCH"
    mkdir "$work/src"
    git archive HEAD | tar -x -C "$work/src"
    # debuild resets PATH, so put back where rustup installs cargo.
    (cd "$work/src" && debuild --prepend-path="${CARGO_HOME:-$HOME/.cargo}/bin" -b -us -uc ${DEBUILD_ARGS:-})
    mv "$work"/*.deb "$dist"/
    ;;
rpm)
    need rpmbuild "Install rpm-build."
    same_version "$(sed -n 's/^Version:[[:space:]]*//p' "$RPM_SPEC")" "$RPM_SPEC"
    sh -c "$FETCH"
    mkdir -p "$work/SOURCES"
    git archive --prefix="$PACKAGE-$VERSION/" -o "$work/SOURCES/$PACKAGE-$VERSION.tar.gz" HEAD
    rpmbuild --define "_topdir $work" -bb "$RPM_SPEC" ${RPMBUILD_ARGS:-}
    mv "$work"/RPMS/*/*.rpm "$dist"/
    ;;
aur)
    need makepkg "Build the Arch package on Arch Linux or a derivative."
    # The recipe's own source is the GitHub repository. Build this checkout's HEAD instead.
    sed -e "s|^pkgver=.*|pkgver=$VERSION|" \
        -e "s|^source=(.*|source=(\"\$_repo::git+file://$root#commit=$(git rev-parse HEAD)\")|" \
        "$PKGBUILD" >"$work/PKGBUILD"
    (cd "$work" && PKGDEST="$dist" SRCDEST="$work" BUILDDIR="$work" makepkg -f ${MAKEPKG_ARGS:-})
    ;;
*)
    echo "$usage" >&2
    exit 2
    ;;
esac
echo "Packages are in $dist"
