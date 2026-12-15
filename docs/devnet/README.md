# Hosted devnet checks · 12 Dec 2026

The test deployments use Solana devnet genesis `EtWTRABZaYq6iMfeYKouRu166VU2xqa1wcaWoxPkrZBG`. Both passed their deployment-specific LiteSVM runs, 46 counter and 25 sealed tests. The counter's placeholder ABI test was excluded for the new ID and run separately with the normal build.

| Example | Program | Deployment |
| --- | --- | --- |
| Counter | `BZi6JV5uuShZEYMFjwoU9b1sBcAweGzS7cPafVbqFgSP` | [Slot 532289663](https://explorer.solana.com/tx/2Lr7EbvZifCAS3TNu7w6N4t2vpmmS1GExukW8gnC6nGFnL27N1XYsgaNcoFHN1S5i9eX7b47xwXZCXGeBpM4WSj6?cluster=devnet) |
| Sealed | `5MZfDNrcG2RkQ4y5zUDidKBmNLD6m2sBmL8oBmzzFXMs` | [Slot 532291267](https://explorer.solana.com/tx/3EQ4CnCCqVAEaBNDfYZVm4CKeNhMjga7cwUEP6XySuHrco5arDHpz5qCQayMbRYEoSfCe88XThoMjLTALC5V8cM3?cluster=devnet) |

## Commit and recovery

[Counter](counter.json) passed 20 checks on devnet-as. The ephemeral board stayed off Solana. The funded sponsor committed both accounts, the follow-up recorded the result once and release restored program ownership. The temporary counter, tally and board closed. The sponsor retained its float.

[Recovery](recovery.json) passed 15 checks on a second run. The counter committed 3. A [Record action with a missing test tally](https://explorer.solana.com/tx/EN9qMzCPU5tY5wP1eDzg7DjcHWFfePGwn6z2WRpCjyLM6u5n6RJcYRtD2PdC8tsVdSkcmXE1PVDJYu4z7wcCrBu?cluster=devnet) failed in slot 532294897 with 0x6b01. The actual tally still held zero records. [Two retries in one transaction](https://explorer.solana.com/tx/3UyBKToFV7MFtej2GSFmmERQQ2DoEE2GbTcDB5AhiEkTu1rnpkPTmfexPqTkqA9HCrsADgB5vhXkGwgPSLuKn3fu?cluster=devnet) produced one record of 3. The script now uses a fresh test destination on each run and also requires a failed transaction signature.

On a fresh counter deployment, run the devnet command in the header comment of [`scripts/spike-counter.mjs`](../../scripts/spike-counter.mjs). It takes the program id (`--program`), the rollup validator's identity (`--validator`) and the keypair file of the program's upgrade authority (`--keypair`), and spends devnet test SOL from that keypair. Then repeat the command with `--retry-action` to reuse the funded sponsor. Only use a devnet test admin. Omit `--send` for a dry run.

## Private rollup

[Private book and crank transcripts](private.txt) include the first run and the follow-up. Before sealing, two sessions read the empty book. Hydra ran three ticks without another client send, stopped and was cancelled. The first test stopped after Seal because the TEE filtered the permission record too. The follow-up with two fresh sessions passed 13 observable checks. A non-member submitted a bid, neither session nor an anonymous reader saw the book, and Solana still showed no bid. The bidder's address history exposed participation. Exact membership, the hidden final amount, hardware attestation and permanent secrecy remain unverified.

[Token transcripts](tokens.txt) include the interrupted attempts. The initial vault transaction never confirmed. The same test mint was reused. The TEE filtered the custodian's associated account, so the next run verified the delegated deposit and used the committed balances for the final check. The wallet and program deposited 300 and 200 test tokens. A transfer of 120 on the TEE left 180 and 320 for release. Both withdrawals landed, the wallet ended at 680, the custodian at 320 and the vault at zero. Both temporary accounts closed, returning 2,895,360 lamports before fees. The final stage passed 8 checks. The mint, vault and associated accounts remain on devnet.

These are isolated examples. They do not establish a product's ability to settle real funds. In particular, the private custody freeze risk documented by Broker is still open.
