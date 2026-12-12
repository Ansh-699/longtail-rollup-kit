// Network guards shared by the two hosted tests of examples/sealed.
import { getBase58Decoder } from "@solana/kit";

import { devnetOnly } from "./lib.mjs";
const DEVNET_TEE = "https://devnet-tee.magicblock.app";
const DEVNET_VALIDATOR = "MTEWGuqxUpYZGFJQcp8tLN7x5v9BSeoFHYWQQ3n3xzo";
export const PLACEHOLDER = getBase58Decoder().decode(Buffer.from("rollup-kit-sealed-example-000000"));

export function setEndpoints(o, needsPayer = true) {
  const devnet = o.has("devnet");
  const probe = o.has("probe");
  if (probe && (o.send || !devnet)) throw new Error("--probe is read-only and requires --devnet without --send");

  if (devnet) {
    // Ignore ambient RPC, keypair and validator defaults. Never send a signed
    // challenge or a transaction to a URL supplied by an untrusted environment.
    o.l1 = (o.get("l1") ?? "https://rpc.magicblock.app/devnet").replace(/\/+$/, "");
    if (!["https://rpc.magicblock.app/devnet", "https://api.devnet.solana.com", "devnet"].includes(o.l1)) {
      throw new Error("use the public Solana or MagicBlock devnet RPC");
    }
    if (o.l1 === "devnet") o.l1 = "https://api.devnet.solana.com";
    const supplied = [o.get("door"), o.get("er")].filter(Boolean).map((url) => url.replace(/\/+$/, ""));
    o.er = o.door = supplied[0] ?? DEVNET_TEE;
    if (![DEVNET_TEE, "https://devnet-tee-as.magicblock.app"].includes(o.door) || supplied.some((url) => url !== o.door)) {
      throw new Error("use one official MagicBlock devnet TEE endpoint for both --door and --er");
    }
    o.validator = o.get("validator") ?? DEVNET_VALIDATOR;
    if (o.validator !== DEVNET_VALIDATOR) throw new Error("validator must match the devnet TEE");
    if (o.send && (!o.get("program") || o.program === PLACEHOLDER)) throw new Error("devnet --send needs --program <sealed program>");
    if (o.send && needsPayer && !o.get("keypair")) throw new Error("Init needs --keypair <dedicated devnet payer>");
    o.program ||= PLACEHOLDER;
  } else {
    o.l1 = o.get("l1") ?? "http://127.0.0.1:8899";
    o.er = o.get("er") ?? "http://127.0.0.1:7799";
    o.door = o.get("door") ?? "http://127.0.0.1:6699";
    o.validator ??= "mAGicPQYBMvcYveUZA5F5UNNwyHvfYh5xkLS2Fr1mev";
    const local = (url) => /^https?:\/\/(?:127\.0\.0\.1|localhost|\[::1\])(?::\d+)?\/?$/.test(url);
    if (![o.l1, o.er, o.door].every(local)) throw new Error("local validators only (or select --devnet)");
    if (!o.program) throw new Error("--program <sealed program id> (or SEALED_PROGRAM_ID)");
  }
}

export async function verifyDevnet(l1, er, validator) {
  await devnetOnly({ send: true }, l1);
  if ((await er.getIdentity().send()).identity !== validator) throw new Error("unexpected TEE identity");
}
