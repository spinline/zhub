import { createHash } from "node:crypto";

export function hashFingerprint(model, manufacturer) {
  const hash = createHash("sha256");
  for (const value of [model, manufacturer]) {
    hash.update(Buffer.of(value == null ? 0 : 1));
    if (value == null) continue;
    const bytes = Buffer.from(value);
    const length = Buffer.alloc(8);
    length.writeBigUInt64LE(BigInt(bytes.length));
    hash.update(length).update(bytes);
  }
  return hash.digest().readBigUInt64LE();
}

export function pack(profiles, provenance) {
  const metadata = Buffer.from(JSON.stringify(provenance));
  const header = Buffer.alloc(16);
  header.write("ZHUBPC01");
  header.writeUInt32LE(profiles.length, 8);
  header.writeUInt32LE(metadata.length, 12);
  const entries = profiles.map(profile => ({
    hash: hashFingerprint(profile.model, profile.manufacturer),
    body: Buffer.from(JSON.stringify(profile)),
  })).sort((a, b) => Number(a.hash > b.hash) - Number(a.hash < b.hash));
  const index = Buffer.alloc(entries.length * 20);
  let offset = header.length + metadata.length + index.length;
  for (const [i, entry] of entries.entries()) {
    if (entries[i - 1]?.hash === entry.hash) throw new Error("duplicate or colliding fingerprint");
    if (!entry.body.length || entry.body.length > 256 * 1024) throw new Error("profile exceeds format limit");
    index.writeBigUInt64LE(entry.hash, i * 20);
    index.writeBigUInt64LE(BigInt(offset), i * 20 + 8);
    index.writeUInt32LE(entry.body.length, i * 20 + 16);
    offset += entry.body.length;
  }
  if (offset > 64 * 1024 * 1024) throw new Error("catalog exceeds format limit");
  return Buffer.concat([header, metadata, index, ...entries.map(entry => entry.body)], offset);
}
