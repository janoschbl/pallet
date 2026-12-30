# Generic guest. Disks, in the order pallet-node attaches them:
#   vda  Nix store (this system, read-only)
#   vdb  runtime image (L1, read-only)  -> /pallet/runtime
#   vdc  game image    (L2, read-only)  -> /pallet/game
#   vdd  data disk     (L3, read-write) -> /pallet/data
#   vde  config disk   (read-only)      -> /pallet/config
{ pkgs, lib, ... }:
{
  system.stateVersion = "26.11";
  networking.hostName = "pallet-guest";

  microvm.hypervisor = "cloud-hypervisor";

  fileSystems = let
    ro = device: fsType: { inherit device fsType; options = [ "ro" "nofail" ]; noCheck = true; };
  in {
    "/pallet/runtime" = ro "/dev/vdb" "erofs";
    "/pallet/game" = ro "/dev/vdc" "erofs";
    "/pallet/data" = { device = "/dev/vdd"; fsType = "ext4"; options = [ "nofail" ]; };
    "/pallet/config" = ro "/dev/vde" "ext4";
  };

  # Ingress is filtered on the host; the guest runs exactly one workload.
  networking.firewall.enable = false;
  networking.useDHCP = false;
  networking.dhcpcd.enable = false;
  services.resolved.enable = false;
  # resolvconf would rewrite /etc/resolv.conf after the agent set it.
  networking.resolvconf.enable = false;
  networking.nameservers = [ "1.1.1.1" "9.9.9.9" ];

  # The serial line carries the agent's log to the host; a login prompt there
  # would hang up the agent's writer.
  systemd.services."serial-getty@ttyS0".enable = false;
  systemd.services."serial-getty@hvc0".enable = false;

  zramSwap = { enable = true; memoryPercent = 50; };

  environment.systemPackages = with pkgs; [ bubblewrap util-linux iproute2 procps ];

  systemd.services.pallet-agent = {
    description = "Pallet agent: network, overlay and the game sandbox";
    wantedBy = [ "multi-user.target" ];
    after = [ "local-fs.target" ];
    path = with pkgs; [ bash coreutils util-linux iproute2 bubblewrap procps gnugrep gawk ];
    serviceConfig = {
      ExecStart = "${pkgs.bash}/bin/bash ${./agent.sh}";
      StandardOutput = "journal";
      StandardError = "journal";
      KillMode = "mixed";
      TimeoutStopSec = 60;
    };
  };
}
