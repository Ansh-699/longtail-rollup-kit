import { AccountRole, address, generateKeyPairSigner } from "@solana/kit";
import { describe, expect, it } from "vitest";

// @ts-expect-error: the script helpers are plain JavaScript with no types.
import { attach, banner, options, send } from "../../scripts/lib.mjs";

const PROGRAM = address("8hi2DusGxPHnQUH57xNrPMhZESvauFQz8HBexFS5jtxX");

describe("script helpers", () => {
  it("reads options from flags, then the environment, then defaults", () => {
    const o = options({ amount: "5", label: undefined }, ["--send", "--l1", "localnet", "--amount", "9", "--validator", "V"], { ER_RPC_URL: "http://rollup", KEYPAIR: "~/keys/k.json", HOME: "/home/u" });
    expect(o.send).toBe(true);
    expect(o.l1).toBe("http://127.0.0.1:8899");
    expect(o.er).toBe("http://rollup");
    expect(o.amount).toBe("9");
    expect(o.label).toBeUndefined();
    expect(o.validator).toBe("V");
    expect(o.keypair.endsWith("/keys/k.json")).toBe(true);
    expect(o.keypair.startsWith("~")).toBe(false);

    const defaults = options({ amount: "5" }, [], {});
    expect([defaults.send, defaults.l1, defaults.er, defaults.amount, defaults.validator]).toEqual([false, "https://api.devnet.solana.com", "https://devnet-as.magicblock.app", "5", undefined]);
    // A flag followed by another flag has no value.
    expect(options({}, ["--validator", "--send"], {}).validator).toBeUndefined();
  });

  it("is a dry run unless told to send: it prints and touches no RPC", async () => {
    const lines: string[] = [];
    const rpc = new Proxy({}, { get: () => { throw new Error("a dry run must not call the RPC"); } });
    const ix = { programAddress: PROGRAM, accounts: [{ address: PROGRAM, role: AccountRole.READONLY }], data: Uint8Array.of(1, 255) };
    const result = await send(options({}, [], {}), rpc, "Init", [ix], null, [], (line: string) => lines.push(line));
    expect(result).toBeNull();
    expect(lines).toEqual(["[dry-run] Init", `  program ${PROGRAM}, 1 accounts, data 01ff`]);

    banner(options({}, [], {}), "counter", (line: string) => lines.push(line));
    expect(lines.at(-1)).toContain("mode local (no delegation)");
    expect(lines.at(-1)).toContain("dry run: pass --send");
  });

  it("attaches signers only to the accounts that sign", async () => {
    const signer = await generateKeyPairSigner();
    const ix = {
      programAddress: PROGRAM,
      accounts: [
        { address: signer.address, role: AccountRole.WRITABLE_SIGNER },
        { address: signer.address, role: AccountRole.WRITABLE },
        { address: PROGRAM, role: AccountRole.READONLY_SIGNER },
      ],
    };
    const attached = attach(ix, [signer]);
    expect(attached.accounts[0].signer).toBe(signer);
    expect(attached.accounts[1].signer).toBeUndefined();
    expect(attached.accounts[2].signer).toBeUndefined();
  });
});
