//! Runtimes (layer L1): the userland a game server runs on.
//!
//! Pterodactyl pins one Docker image per game. Pallet keeps exactly those
//! userlands but ships them as read-only erofs images built from the same
//! digest-pinned OCI image, so a game behaves in a microVM the way it already
//! behaves on Wings.

use serde::{Deserialize, Serialize};
use std::fmt;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RuntimeId(pub String);

impl fmt::Display for RuntimeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A runtime Pallet knows how to provide.
pub struct RuntimeDef {
    pub id: &'static str,
    pub family: Family,
    /// OCI image the runtime layer is flattened from.
    pub oci: &'static str,
    pub description: &'static str,
}

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Family {
    /// Native Linux binaries with Steam's glibc/lib32 expectations.
    Native,
    /// Source/GoldSrc engine (srcds/hlds), 32-bit heavy.
    Source,
    Java,
    Dotnet,
    /// Windows server binaries under Wine.
    Wine,
    /// Windows server binaries under GE-Proton.
    Proton,
}

pub const RUNTIMES: &[RuntimeDef] = &[
    RuntimeDef {
        id: "steamrt-debian",
        family: Family::Native,
        oci: "ghcr.io/ptero-eggs/steamcmd:debian",
        description: "Debian with SteamCMD libraries (lib32gcc, glibc). Default for native Linux servers.",
    },
    RuntimeDef {
        id: "steamrt-ubuntu",
        family: Family::Native,
        oci: "ghcr.io/ptero-eggs/steamcmd:ubuntu",
        description: "Ubuntu variant for servers built against newer glibc.",
    },
    RuntimeDef {
        id: "steamrt-sniper",
        family: Family::Native,
        oci: "ghcr.io/ptero-eggs/steamcmd:sniper",
        description: "Steam Runtime 3 (sniper), required by CS2 and newer Source 2 / UE5 servers.",
    },
    RuntimeDef {
        id: "srcds",
        family: Family::Source,
        oci: "ghcr.io/pterodactyl/games:source",
        description: "Source/GoldSrc dedicated servers (TF2, CS:S, HL2DM, CS 1.6 ...).",
    },
    RuntimeDef {
        id: "rust",
        family: Family::Native,
        oci: "ghcr.io/pterodactyl/games:rust",
        description: "Facepunch Rust server image.",
    },
    RuntimeDef {
        id: "java-8",
        family: Family::Java,
        oci: "ghcr.io/ptero-eggs/yolks:java_8@sha256:5fc84009960f84852876144fccc4fc70393d6cbdc810f911deefaa8a0dc9552b",
        description: "Temurin 8 (Minecraft up to 1.16.x, Forge 1.12 and older).",
    },
    RuntimeDef {
        id: "java-17",
        family: Family::Java,
        oci: "ghcr.io/ptero-eggs/yolks:java_17@sha256:5b1e61c81e8b6330af2a5dfcc829aaeb47bf5bad3a194b3d171d74a74d97d10d",
        description: "Temurin 17 (Minecraft 1.17 to 1.20.4).",
    },
    RuntimeDef {
        id: "java-21",
        family: Family::Java,
        oci: "ghcr.io/ptero-eggs/yolks:java_21@sha256:8ca6ecdf8faf38df3bad36e8a652e21500d5075ea9872108ee38a1fb6aa38aa8",
        description: "Temurin 21 (Minecraft 1.20.5+).",
    },
    RuntimeDef {
        id: "java-25",
        family: Family::Java,
        oci: "ghcr.io/pterodactyl/yolks:java_25@sha256:8d9108c10e27fff43db23b37fe4396a0189e4cd9987e3e5fec161d462a40def8",
        description: "Temurin 25 (current Minecraft).",
    },
    RuntimeDef {
        id: "dotnet-6",
        family: Family::Dotnet,
        oci: "ghcr.io/pelican-eggs/yolks:dotnet_6@sha256:65d660dc547b04031d56256b61fa68d567dfe3f5e3450981862bab312d406a04",
        description: ".NET 6 (CryoFall).",
    },
    RuntimeDef {
        id: "dotnet-8",
        family: Family::Dotnet,
        oci: "ghcr.io/ptero-eggs/yolks:dotnet_8@sha256:0cd2a394436ea997b958bd6a445982a443c8dcf1ab89526e44a45526d2c537a3",
        description: ".NET 8 (Romestead).",
    },
    RuntimeDef {
        id: "dotnet-steamcmd",
        family: Family::Dotnet,
        oci: "ghcr.io/ptero-eggs/steamcmd:dotnet@sha256:7facd2f6c4294f8a337b68510b741cc6b91a49ddb93604530ada4a484d5ae78c",
        description: "SteamCMD image with .NET (Eco).",
    },
    RuntimeDef {
        id: "dotnet-runtime",
        family: Family::Dotnet,
        oci: "mcr.microsoft.com/dotnet/runtime@sha256:a365ce6a50b09176855d085c69da3fc1204a48432e36087e9a208f6e5860e235",
        description: "Microsoft .NET runtime (Vintage Story).",
    },
    RuntimeDef {
        id: "wine",
        family: Family::Wine,
        oci: "ghcr.io/ptero-eggs/yolks:wine_latest@sha256:c4a568368180fc9eb88e1a2db847ec157b90e3e849e04239ee26f4a62e02c1e3",
        description: "Wine + Xvfb for Windows-only servers (Icarus, Sons of the Forest, Moria ...).",
    },
    RuntimeDef {
        id: "proton-ge8",
        family: Family::Proton,
        oci: "ghcr.io/ptero-eggs/steamcmd:proton_8@sha256:9d087531cbc1a75d783d707a0b16c0cf030a320770eb941fff1afa054e9e3dc4",
        description: "GE-Proton 8 with private prefix (ARK: Survival Ascended).",
    },
];

impl RuntimeId {
    pub fn def(&self) -> Option<&'static RuntimeDef> {
        RUNTIMES.iter().find(|r| r.id == self.0)
    }

    /// Map the Docker image a catalog entry pins today to a Pallet runtime.
    pub fn from_legacy_image(image: &str) -> Self {
        let repo = image.split('@').next().unwrap_or(image);
        let id = RUNTIMES
            .iter()
            .find(|r| r.oci.split('@').next() == Some(repo))
            .map(|r| r.id)
            .unwrap_or("steamrt-debian");
        RuntimeId(id.to_string())
    }
}
