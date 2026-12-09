import { address } from "@solana/kit";
import { describe, expect, it } from "vitest";

import { Data, View, view } from "../src/index.js";

const KEY = address("DELeGGvXpWV2fqJUhqcF5ZSYMS4JTLjteaAMARRSaeSh");

describe("Data and View", () => {
  it("writes little-endian fields the View reads back", () => {
    const bytes = new Data(7).u8(255).u16(0x1234).u32(0xdeadbeef).u64(2n ** 64n - 1n).i64(-2).i64("9223372036854775807").key(KEY).raw([1, 2, 3]).done();
    expect(bytes.length).toBe(1 + 1 + 2 + 4 + 8 + 8 + 8 + 32 + 3);
    const v = new View(bytes);
    expect([v.u8(0), v.u8(1), v.u16(2), v.u32(4)]).toEqual([7, 255, 0x1234, 0xdeadbeef]);
    expect([v.u64(8), v.i64(16), v.i64(24)]).toEqual([2n ** 64n - 1n, -2n, 2n ** 63n - 1n]);
    expect(v.key(32)).toBe(KEY);
    expect(Array.from(v.slice(64, 3))).toEqual([1, 2, 3]);
    expect(Array.from(bytes.subarray(2, 4))).toEqual([0x34, 0x12]);
  });

  it("writes and reads signed 32-bit fields", () => {
    const bytes = new Data().i32(-125).i32(2 ** 31 - 1).i32(-(2 ** 31)).i32(0).done();
    expect(Array.from(bytes.subarray(0, 4))).toEqual([0x83, 0xff, 0xff, 0xff]);
    const v = new View(bytes);
    expect([v.i32(0), v.i32(4), v.i32(8), v.i32(12)]).toEqual([-125, 2 ** 31 - 1, -(2 ** 31), 0]);
    expect(v.u32(0)).toBe(2 ** 32 - 125);
    expect(() => new Data().i32(2 ** 31)).toThrow(RangeError);
    expect(() => new Data().i32(-(2 ** 31) - 1)).toThrow(RangeError);
    expect(() => new Data().i32(0.5)).toThrow(RangeError);
  });

  it("has no opcode byte unless given one", () => {
    expect(Array.from(new Data().u8(1).done())).toEqual([1]);
    expect(Array.from(new Data(0).done())).toEqual([0]);
  });

  it("refuses values that do not fit", () => {
    expect(() => new Data().u8(256)).toThrow(RangeError);
    expect(() => new Data().u8(-1)).toThrow(RangeError);
    expect(() => new Data().u16(1.5)).toThrow(RangeError);
    expect(() => new Data().u32(2 ** 32)).toThrow(RangeError);
    expect(() => new Data().u64(-1)).toThrow(RangeError);
    expect(() => new Data().u64(2n ** 64n)).toThrow(RangeError);
    expect(() => new Data().i64(2n ** 63n)).toThrow(RangeError);
    expect(() => new Data().i64(-(2n ** 63n) - 1n)).toThrow(RangeError);
    expect(Array.from(new Data().i64(-(2n ** 63n)).done())).toEqual([0, 0, 0, 0, 0, 0, 0, 0x80]);
  });

  it("checks size and discriminator before reading an account", () => {
    const account = new Uint8Array(24);
    account.set(new TextEncoder().encode("MYTHING_"));
    expect(view(account, 24, "MYTHING_").u8(8)).toBe(0);
    expect(() => view(account, 25, "MYTHING_")).toThrow("too short");
    expect(() => view(account, 24, "OTHER___")).toThrow("not a OTHER___ account");
    // A view over a slice of a larger buffer reads from the slice, not the buffer.
    const padded = new Uint8Array(40);
    padded.set([9, 0, 0, 0, 0, 0, 0, 0], 8);
    expect(new View(padded.subarray(8)).u64(0)).toBe(9n);
  });
});
