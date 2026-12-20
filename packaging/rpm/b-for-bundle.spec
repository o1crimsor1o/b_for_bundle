Name:           b-for-bundle
Version:        0.1.0
Release:        1%{?dist}
Summary:        Pack loose-file Fallout 76 mods into one BA2
License:        MIT
URL:            https://github.com/o1crimsor1o/b_for_bundle
Source0:        %{name}-%{version}.tar.gz
ExclusiveArch:  x86_64

BuildRequires:  gcc
BuildRequires:  make
Requires:       hicolor-icon-theme
Requires:       libglvnd-egl
Requires:       libglvnd-glx
Requires:       libxkbcommon
Requires:       xdg-desktop-portal
Recommends:     libwayland-client
Recommends:     libwayland-cursor
Recommends:     libwayland-egl
Recommends:     libX11
Recommends:     libXcursor
Recommends:     libXi
Recommends:     libxkbcommon-x11
Recommends:     libXrandr
Recommends:     zenity

# The release builds carry no debug information to split out.
%global debug_package %{nil}

%description
B for Bundle is a desktop app that merges several loose-file Fallout 76 mods
into one shared BA2 archive, in load order, and shows which files each mod
overrides before it builds.

%prep
%autosetup

%build
%make_build build CARGO_ARGS=--frozen

%install
make install DESTDIR="%{buildroot}" PREFIX=%{_prefix} BINDIR=%{_bindir} APPDIR=%{_datadir}/applications ICONDIR=%{_datadir}/icons/hicolor CARGO_ARGS=--frozen

%check
make test CARGO_ARGS=--frozen

%files
%license LICENSE
%doc README.md CHANGELOG.md
%{_bindir}/b-for-bundle
%{_datadir}/applications/b-for-bundle.desktop
%{_datadir}/icons/hicolor/*/apps/b-for-bundle.png

%changelog
* Fri Dec 18 2026 o1CRiMSON1o <166033026+o1crimsor1o@users.noreply.github.com> - 0.1.0-1
- First package.
