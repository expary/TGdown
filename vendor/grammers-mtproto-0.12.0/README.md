# grammers-mtproto

This library implements the [Mobile Transport Protocol], and is capable
of creating, encrypting, decrypting and parsing messages without performing
any I/O.

[Mobile Transport Protocol]: https://core.telegram.org/mtproto

## TGdown packaging

Vendored from the grammers-mtproto 0.12.0 crate, upstream commit
e61cf8585e1e9969ab81eda9fb4725a1500e2d86. The original crates.io archive
has SHA-256 fc95dd02ac37101d8121e5098706a9c9b342e855ca7d7b8b5daa91ec7b119649.

The only source change is in src/mtp/encrypted.rs. We skip optional outgoing
gzip for upload.saveBigFilePart, since compressing each video chunk at level 9
blocks the sender. All other RPCs keep the upstream compression policy. The
public SenderPool configuration in 0.12.0 does not expose this option. Remove
the patch when upstream exposes a per-request setting or equivalent behavior.
