# NeoForge client-output fixtures

These project the original `install_profile.json` down to the client runtime coordinates, relevant processor arguments/sides, and universal library. The source archives were read as ZIP data and not executed. The SHA-256 values identify the original metadata member, not the projection or installer.

- [21.1.268](https://maven.neoforged.net/releases/net/neoforged/neoforge/21.1.268/neoforge-21.1.268-installer.jar): `1a2f6e1b3f6133c1281f8919afdacf33d5ef98ab2249d45498ca151a379f5f05`
- [21.11.48](https://maven.neoforged.net/releases/net/neoforged/neoforge/21.11.48/neoforge-21.11.48-installer.jar): `ceb653d3b1a1e899a7761a7943796416eeaaf66e42fa7b9223019a6649e127e5`
- [26.2.0.95](https://maven.neoforged.net/releases/net/neoforged/neoforge/26.2.0.95/neoforge-26.2.0.95-installer.jar): `9702dda697408a21d1624f6cf13c91e26f51dbc0350e45e1c16fd9e2ce61aa02`

[Forge 47.2.0 for Minecraft 1.20.1](https://files.minecraftforge.net/net/minecraftforge/forge/index_1.20.1.html)
is projected the same way. The original source installer matched Forge's
published SHA-1 `ded43dd18b3a1dd5098b114c28432224d72bd9f7`; it was
read as data, not executed.

Two more official Maven installers were inspected as ZIP files (no execution)
to retain earlier/newer Forge layouts rather than assuming one NeoForge schema:
- [1.16.5 / 36.2.34](https://maven.minecraftforge.net/net/minecraftforge/forge/1.16.5-36.2.34/forge-1.16.5-36.2.34-installer.jar) uses spec 0 and `--out-jar` for the SRG step. Original JAR SHA-1: `ab306b654c44d659ce69da5d4f87590b66dc91e8`.
- [1.21.1 / 52.0.8](https://maven.minecraftforge.net/net/minecraftforge/forge/1.21.1-52.0.8/forge-1.21.1-52.0.8-installer.jar) has PATCHED but no separate EXTRA/SRG. Original JAR SHA-1: `930b61cc5330e890e45fc25ddd9749413eaa5a87`.
