# Sealed book on MagicBlock devnet

Run from the rollup-kit root with Node 24 and the TypeScript package built by `pnpm install --frozen-lockfile`. Local validators remain the default. The local command is in the root README.

```sh
node scripts/spike-sealed.mjs --devnet
node scripts/spike-sealed.mjs --devnet --crank
node scripts/spike-sealed.mjs --devnet --probe
```

The first two commands build offline plans with and without a Hydra crank. The probe checks the Solana devnet genesis, TEE validator identity, permission program and book rent. These commands use no wallet or signature. Supply `--program "$ID"` to the probe to check an executable and unused book and permission addresses. Only use a deployment you trust and have verified as the sealed example.

## Funded test

A fresh deployment of `examples/sealed` built with `SEALED_PROGRAM_ID="$ID"` is required. **This is a one-use book.** The example uses a single fixed PDA and has no instruction to undelegate or close it. A failure after Init can leave its rent locked and require another deployment for a clean run. Use only disposable devnet SOL and a dedicated test payer. The script has no deployment command and requests no devnet airdrops.

```sh
node scripts/spike-sealed.mjs --devnet --program "$ID" --probe
node scripts/spike-sealed.mjs --devnet --crank --program "$ID" --keypair "$DEVNET_PAYER_FILE" --send
```

The payer signs one Solana Init. Two fresh in-memory keys separately authenticate through the private endpoint and sign Seal and PlaceBid. The probe uses `https://rpc.magicblock.app/devnet` and `https://devnet-tee.magicblock.app` by default. It also accepts `--l1 devnet` (Solana public RPC) and `--door https://devnet-tee-as.magicblock.app`. It checks the validator identity before loading a key. The private keys, tokenized endpoints and authentication responses stay out of the report.

A devnet rent query on 12 Dec 2026 returned 679,800 lamports for a 136-byte book. The program adds 22,400 lamports to sponsor the permission and crank. Allow about 0.01 devnet SOL for Init including delegation accounts and fees. This is an estimate. For the separate deployment, a 67,056-byte SBF gave a ProgramData rent estimate of 0.1731 devnet SOL at exact size or 0.3458 at double size. Allow about 0.55 devnet SOL for deployment including the temporary buffer and fees. Recheck the actual binary and cluster rent when deploying.

## Optional crank and recovery

With `--crank`, the program schedules three ticks at intervals of 40 rollup slots after the book becomes visible to both sessions. The script checks the Hydra owner and the book’s crank address, waits up to 45 seconds for the tick count to increase by three, checks again after another three seconds, and cancels the crank it scheduled. The book sponsors the crank. A crank failure is counted in the final exit status. The privacy checks still run if the empty book remains readable. Omit `--crank` to test privacy alone.

If a run stopped after Init and before Seal, resume with the same program and validator. Preview by omitting `--send`.

```sh
node scripts/spike-sealed.mjs --devnet --resume --crank --program "$ID" --send
```

Resume skips Init and leaves the base payer file unopened. It still creates fresh rollup identities, authenticates and sends rollup transactions with `--send`. It requires a delegated, bid-free Solana book and two independent sessions that both read the program-owned, bid-free book on the rollup with no permission. A prior crank is never cancelled by the resumed run. If one is already present, the optional crank check fails and the privacy checks continue. A sealed book or a book with bids requires a fresh deployment for another rehearsal.

## Evidence and limits

The script checks that both wallets could read the empty book before sealing, then checks the book-bound private permission, visibility through each session and anonymously, and transaction redaction. A transport failure, rate limit or malformed JSON fails the run. A successful devnet PlaceBid confirms that the example accepted an outsider's signed instruction. Only the local harness reads the hidden final values through its validator port. The devnet check also samples the public Solana book after the bid. It cannot prove permanent privacy, attest the hardware, or rule out later commits. Bidder transaction history may still expose participation.

The optional crank verifies bounded autonomous execution only. The detailed timing, rent refunds and ephemeral SPL token custody have separate local rehearsals. Keep commit and reveal available until the private rollup meets all required gates.

## Hosted test results and retries

See the [devnet transcripts](../docs/devnet/README.md). The hosted endpoint filters permission records. The script treats explicit null responses through both sessions as unavailable evidence and still requires the book to disappear before an outsider submits a bid. It never counts a filtered permission as proof of the member count.

After a successful Seal, `--verify-sealed` runs only the behavioral checks and submits another test bid with a fresh signer when given `--send`. It cannot establish the earlier visibility or identify the original sealer. It needs neither a payer file nor an airdrop.

```sh
node scripts/spike-sealed.mjs --devnet --program "$ID" --verify-sealed
node scripts/spike-espl.mjs --devnet --program "$ID" --probe
node scripts/spike-espl.mjs --devnet --program "$ID" --keypair "$DEVNET_PAYER_FILE" --send
```

The token rehearsal creates a disposable six-decimal mint and returns both temporary account rents to its payer. If interrupted before vault creation or after the atomic deposit and delegation, add `--resume-mint <test mint>` to verify the payer, supply and balances before continuing. Other intermediate states require separate reconciliation. Never use a shared or valuable mint.
