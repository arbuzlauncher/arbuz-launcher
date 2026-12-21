# macOS native selection fixtures

Each JSON file projects the matching official Mojang version manifest to its Java version and macOS LWJGL-native entries. These are metadata-only tests; no game or native code runs.

- [1.16.5](https://piston-meta.mojang.com/v1/packages/fba9f7833e858a1257d810d21a3a9e3c967f9077/1.16.5.json)
- [1.18.2](https://piston-meta.mojang.com/v1/packages/1a561f13f2d007d968f01636e726bbb5aabbf01f/1.18.2.json)
- [1.21.1](https://piston-meta.mojang.com/v1/packages/467f556e32880aa59b8eb2d209e83d96202cf94a/1.21.1.json)

The [3.2.1 macOS native JAR](https://libraries.minecraft.net/org/lwjgl/lwjgl/3.2.1/lwjgl-3.2.1-natives-macos.jar) has manifest SHA-1 `5a4c271d150906858d475603dcb9479453c60555`. Its `liblwjgl.dylib` starts with `cf fa ed fe 07 00 00 01`: thin little-endian 64-bit Mach-O, CPU type x86_64, not a universal binary. 1.21.1 instead supplies an explicit ARM64 native.

The two 1.8.9 native projections preserve every row with a `natives` map from
the Mojang 1.8.9 version JSON and the [LegacyFabric 0.16.14 overlay](https://meta.legacyfabric.net/v2/versions/loader/1.8.9/0.16.14/profile/json).
The Mojang OS X 2.9.2 JAR's Mach-O contains i386/x86_64 slices, not ARM64.
The override's OS X native archive includes an ARM64 LWJGL library. This is
metadata selection evidence, not a game test on macOS.
