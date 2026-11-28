"use strict";
// Independent browser-cursor-wss v1 byte fixtures; no production encoder.
const u32 = (value) => { const b = Buffer.alloc(4); b.writeUInt32BE(value); return b; };
const i32 = (value) => { const b = Buffer.alloc(4); b.writeInt32BE(value); return b; };
const u16 = (value) => { const b = Buffer.alloc(2); b.writeUInt16BE(value); return b; };
const u64 = (value) => { const b = Buffer.alloc(8); b.writeBigUInt64BE(BigInt(value)); return b; };
const id = (value) => Buffer.concat([Buffer.alloc(8), u64(value)]);
function record(kind, body, parent = 7) {
    const header = Buffer.alloc(24);
    header.write("FRD0"); header.writeUInt16BE(kind, 6);
    header.writeUInt32BE(body.length, 12); header.writeUInt32BE(parent, 16);
    return Buffer.concat([header, body]);
}
function view({ media = 19, boot = 11, os = 12, session = 13, display = 21, geometry = 0, configuration = 0, recovery = 0, viewport = 0 } = {}) {
    return Buffer.concat([u32(media), ...[boot, os, session, display].map(id), ...[geometry, configuration, recovery, viewport].map(u64)]);
}
function shape({ shapeId = 1, width = 32, height = 32, hotspotX = 2, hotspotY = 3, scale = 1000, flags = 1, pixels = Buffer.alloc(width * height * 4, 128), parent = 7 } = {}) {
    return record(0x38, Buffer.concat([u32(shapeId), ...[width, height, hotspotX, hotspotY, scale].map(u16), Buffer.from([flags]), u32(pixels.length), pixels]), parent);
}
function position({ shapeId = 1, x = 10, y = 20, geometry = 0, sequence = 1, flags = 1, sampled = 22000, parent = 7, binding = {} } = {}) {
    return record(0x39, Buffer.concat([view(binding), u64(sampled), u32(shapeId), i32(x), i32(y), u64(geometry), u64(sequence), Buffer.from([flags])]), parent);
}
function ack(sequence = 1, binding = {}) { return record(0x3a, Buffer.concat([view(binding), u64(sequence)])); }
module.exports = { shape, position, ack };
