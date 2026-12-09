/**
 * Program error lookup. A program's client merges its own table with the
 * kit's: `programError(failure, { ...KIT_ERRORS, ...MY_ERRORS })`.
 */
export type ErrorTable = Record<number, { name: string; message: string }>;

/** `rollup_kit::Error`. `ts/test/fixtures.test.ts` fails when the two lists differ. */
export const KIT_ERRORS: ErrorTable = {
  0x6b00: { name: "InvalidInstruction", message: "The program did not understand the request." },
  0x6b01: { name: "InvalidAccount", message: "An account in the request is wrong or not ready yet." },
  0x6b02: { name: "AlreadyInitialized", message: "That account already exists." },
  0x6b03: { name: "ArithmeticOverflow", message: "The amount is too large." },
  0x6b04: { name: "Unauthorized", message: "This key may not do that." },
  0x6b05: { name: "MagicBlockInvalidAccount", message: "A rollup account in the request is wrong." },
  0x6b06: { name: "InvalidValue", message: "The posted value must be positive." },
  0x6b07: { name: "ConfidenceTooWide", message: "The posted value is too uncertain." },
  0x6b08: { name: "StalePost", message: "The posted value is not newer than the last one." },
  0x6b09: { name: "MoveTooLarge", message: "The posted value moved too far at once." },
};

export interface ProgramError {
  code: number;
  name: string;
  message: string;
}

/** The custom program error in a transaction error or its logs, if `table` knows it. */
export function programError(failure: unknown, table: ErrorTable = KIT_ERRORS): ProgramError | null {
  const text = typeof failure === "string" ? failure : JSON.stringify(failure, (_, v) => (typeof v === "bigint" ? v.toString() : v));
  const json = /"Custom"\s*:\s*"?(\d+)/.exec(text ?? "");
  const log = /custom program error: 0x([0-9a-f]+)/i.exec(text ?? "");
  const code = json ? Number(json[1]) : log ? Number.parseInt(log[1], 16) : null;
  if (code === null) return null;
  const known = table[code];
  return known ? { code, ...known } : null;
}
