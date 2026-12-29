Name:           lyra
Version:        %{?_version}%{!?_version:0.1.0}
Release:        1%{?dist}
Summary:        Ultra-lightweight desktop YouTube Music client
License:        MIT
URL:            https://github.com/ixo-project/lyra

Requires:       alsa-lib
Requires:       fontconfig
Requires:       dbus-libs
Recommends:     webkit2gtk4.1
Recommends:     yt-dlp
Recommends:     ffmpeg

%description
Ultra-lightweight cross-platform desktop YouTube Music client built in Rust
and Slint with streaming audio, synced lyrics, offline downloads, playlist
transfer, and custom Discord Rich Presence.

%install
mkdir -p %{buildroot}%{_bindir}
mkdir -p %{buildroot}%{_datadir}/applications
mkdir -p %{buildroot}%{_datadir}/icons/hicolor/256x256/apps

install -Dm755 %{_sourcedir}/lyra %{buildroot}%{_bindir}/lyra
install -Dm755 %{_sourcedir}/lyra-login %{buildroot}%{_bindir}/lyra-login
install -Dm644 %{_sourcedir}/lyra.desktop %{buildroot}%{_datadir}/applications/lyra.desktop
install -Dm644 %{_sourcedir}/lyra.png %{buildroot}%{_datadir}/icons/hicolor/256x256/apps/lyra.png

%files
%{_bindir}/lyra
%{_bindir}/lyra-login
%{_datadir}/applications/lyra.desktop
%{_datadir}/icons/hicolor/256x256/apps/lyra.png

%changelog
* Tue Dec 29 2026 ixo-project - 0.1.0-1
- Initial RPM packaging for Lyra desktop client
