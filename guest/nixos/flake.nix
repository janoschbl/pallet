{
  description = "Pallet guest: one generic microVM image for every game";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    microvm = {
      url = "github:microvm-nix/microvm.nix";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs = { self, nixpkgs, microvm }:
    let
      system = "x86_64-linux";
      pkgs = nixpkgs.legacyPackages.${system};
      guest = nixpkgs.lib.nixosSystem {
        inherit system;
        modules = [ microvm.nixosModules.microvm ./guest.nix ];
      };
      cfg = guest.config;
    in {
      nixosConfigurations.pallet-guest = guest;
      # What pallet-node needs to boot the guest with cloud-hypervisor directly.
      packages.${system}.default = pkgs.writeText "pallet-guest.json" (builtins.toJSON {
        kernel = "${cfg.microvm.kernel.dev}/vmlinux";
        initrd = cfg.microvm.initrdPath;
        store_disk = "${cfg.microvm.storeDisk}";
        cmdline = "console=ttyS0 reboot=t panic=-1 ${toString cfg.microvm.kernelParams}";
      });
    };
}
