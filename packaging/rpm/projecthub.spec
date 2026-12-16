%global debug_package %{nil}

Name:           projecthub
Version:        %{?_version}%{!?_version:0.4.1}
Release:        1%{?dist}
Summary:        Manage isolated Linux project environments with rootless Podman
License:        MIT
URL:            https://github.com/aToom13/ProjectHub
ExclusiveArch:  x86_64

%if 0%{?suse_version}
Recommends:     podman crun tmux passt shadow jq tar curl
%else
Recommends:     podman crun tmux passt shadow-utils jq tar curl
%endif

%description
ProjectHub runs trusted project workspaces inside rootless Podman containers
with isolated per-project HOME directories, configurable security capabilities,
tmux session persistence, and an optional local MCP server (phub-mcp).

%prep
# Prebuilt binaries supplied via %_sourcedir

%build
# Prebuilt binaries

%install
rm -rf %{buildroot}
install -Dm755 %{_sourcedir}/phub %{buildroot}%{_bindir}/phub
install -Dm755 %{_sourcedir}/phub-mcp %{buildroot}%{_bindir}/phub-mcp
if [ -f %{_sourcedir}/LICENSE ]; then
    install -Dm644 %{_sourcedir}/LICENSE %{buildroot}/usr/share/licenses/%{name}/LICENSE
fi
if [ -f %{_sourcedir}/README.md ]; then
    install -Dm644 %{_sourcedir}/README.md %{buildroot}/usr/share/doc/%{name}/README.md
fi

%files
%license /usr/share/licenses/%{name}/LICENSE
%doc /usr/share/doc/%{name}/README.md
%{_bindir}/phub
%{_bindir}/phub-mcp
