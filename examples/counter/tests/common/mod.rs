//! The counter's own test helpers on top of `rollup_kit_test::Env`: PDAs and
//! one method per instruction. Each method appends the rollup tails when the
//! world was initialised with a validator.
#![allow(dead_code, unused_imports)]

pub use counter::{
    opcode::*, Board, Config, Counter, Error, Sponsor, Tally, ACTION_BUMP, BOARD_SEED, CONFIG_SEED,
    COUNTER_SEED, ID, MAX_REFERENCE_AGE, MAX_SESSION_SECONDS, SPONSOR_SEED, TALLY_SEED,
};
pub use rollup_kit::{reference::Slot, session::Session, Error as KitError};
pub use rollup_kit_test::*;

pub const LOCAL: [u8; 32] = [0; 32];
pub const VALIDATOR: [u8; 32] = [7; 32];
pub const HOUR: i64 = 3_600;
/// The nonce `World::init_board` makes the board with.
pub const NONCE: [u8; 8] = [9; 8];

pub fn pda(seeds: &[&[u8]]) -> Address {
    Address::find_program_address(seeds, &ID).0
}
pub fn config() -> Address {
    pda(&[CONFIG_SEED])
}
pub fn sponsor() -> Address {
    pda(&[SPONSOR_SEED])
}
/// The board `World::init_board` makes: `["board", NONCE]`.
pub fn board() -> Address {
    board_at(&NONCE)
}
pub fn board_at(nonce: &[u8; 8]) -> Address {
    pda(&[BOARD_SEED, nonce])
}
pub fn counter(owner: &Address) -> Address {
    pda(&[COUNTER_SEED, owner.as_ref()])
}
pub fn tally(owner: &Address) -> Address {
    pda(&[TALLY_SEED, owner.as_ref()])
}
pub fn session(owner: &Address, key: &Address) -> Address {
    pda(&[b"session", owner.as_ref(), key.as_ref()])
}

type Sent = Result<TransactionMetadata, String>;

pub struct World {
    pub env: Env,
    pub reporter: Keypair,
    pub validator: [u8; 32],
}

impl World {
    /// The program loaded, nothing initialised. The admin is `env.payer`,
    /// which is also the program's upgrade authority.
    pub fn new() -> Self {
        let mut env = Env::new(ID, program_so!("counter"));
        let admin = env.payer.pubkey();
        env.set_upgrade_authority(Some(admin));
        let reporter = env.funded(Keypair::new_from_array([3; 32]));
        Self {
            env,
            reporter,
            validator: LOCAL,
        }
    }

    /// Initialised in local mode, with a board.
    pub fn local() -> Self {
        let mut world = Self::new();
        world.init(LOCAL).expect("Init");
        world.init_board().expect("InitBoard");
        world
    }

    pub fn rollup(&self) -> bool {
        self.validator != LOCAL
    }

    pub fn admin(&self) -> Address {
        self.env.payer.pubkey()
    }

    pub fn init(&mut self, validator: [u8; 32]) -> Sent {
        self.validator = validator;
        let mut data = vec![INIT];
        data.extend_from_slice(&validator);
        data.extend_from_slice(self.reporter.pubkey().as_ref());
        let mut accounts = self.init_accounts();
        if self.rollup() {
            accounts.extend(self.env.delegation_tail(&sponsor()));
        }
        self.env.send_payer(self.env.ix(data, accounts))
    }

    /// `Init`'s accounts before the delegation tail.
    pub fn init_accounts(&self) -> Vec<AccountMeta> {
        vec![
            ws(self.admin()),
            w(config()),
            w(sponsor()),
            r(SYSTEM),
            r(self.env.program_data()),
        ]
    }

    /// A funded wallet with an open counter.
    pub fn user(&mut self, seed: u8) -> Keypair {
        let owner = self.env.funded(Keypair::new_from_array([seed; 32]));
        self.open(&owner).expect("Open");
        owner
    }

    pub fn open(&mut self, owner: &Keypair) -> Sent {
        let key = owner.pubkey();
        let mut accounts = vec![
            ws(key),
            r(config()),
            w(counter(&key)),
            w(tally(&key)),
            r(SYSTEM),
        ];
        if self.rollup() {
            accounts.extend(self.env.delegation_tail(&counter(&key)));
        }
        self.env.send(self.env.ix(vec![OPEN], accounts), &[owner])
    }

    pub fn init_board(&mut self) -> Sent {
        self.init_board_at(NONCE)
    }

    /// `InitBoard` with `nonce`. In rollup mode the board is staged for the
    /// mock Magic program first, unless something is at its address.
    pub fn init_board_at(&mut self, nonce: [u8; 8]) -> Sent {
        let board = board_at(&nonce);
        if self.rollup() && !self.env.exists(&board) {
            self.env.stage_ephemeral(board, size_of::<Board>());
        }
        let accounts = vec![
            ws(self.admin()),
            r(config()),
            w(sponsor()),
            w(board),
            r(SYSTEM),
            w(MAGIC_VAULT),
            r(MAGIC_PROGRAM),
        ];
        let mut data = vec![INIT_BOARD];
        data.extend_from_slice(&nonce);
        self.env.send_payer(self.env.ix(data, accounts))
    }

    /// The nonce the sponsor keeps for the board.
    pub fn board_nonce(&self) -> [u8; 8] {
        self.env.get::<Sponsor>(&sponsor()).board_nonce
    }

    pub fn post_as(
        &mut self,
        reporter: &Keypair,
        value: i64,
        confidence: u64,
        publish_time: i64,
    ) -> Sent {
        let mut data = vec![POST_REFERENCE];
        data.extend_from_slice(&value.to_le_bytes());
        data.extend_from_slice(&confidence.to_le_bytes());
        data.extend_from_slice(&publish_time.to_le_bytes());
        let accounts = vec![
            rs(reporter.pubkey()),
            r(config()),
            r(sponsor()),
            w(board_at(&self.board_nonce())),
        ];
        self.env.send(self.env.ix(data, accounts), &[reporter])
    }

    /// Advances the clock one second and posts `value` with no confidence
    /// interval.
    pub fn post(&mut self, value: i64) {
        let now = self.env.now + 1;
        self.env.set_time(now);
        let reporter = self.reporter.insecure_clone();
        self.post_as(&reporter, value, 0, now)
            .expect("PostReference");
    }

    /// `Bump` signed by `signer` for `owner`'s counter, with the session
    /// account when one is given.
    pub fn bump(
        &mut self,
        signer: &Keypair,
        owner: &Address,
        amount: u64,
        session: Option<Address>,
    ) -> Sent {
        let mut data = vec![BUMP];
        data.extend_from_slice(&amount.to_le_bytes());
        let mut accounts = vec![
            rs(signer.pubkey()),
            w(counter(owner)),
            r(sponsor()),
            r(board_at(&self.board_nonce())),
        ];
        accounts.extend(session.map(r));
        self.env.send(self.env.ix(data, accounts), &[signer])
    }

    fn commit_tail(&self) -> Vec<AccountMeta> {
        if self.rollup() {
            commit_tail(&self.validator)
        } else {
            vec![]
        }
    }

    /// `Settle` signed by `signer` for `owner`'s counter.
    pub fn settle_as(&mut self, signer: &Keypair, owner: &Address) -> Sent {
        let mut accounts = vec![
            rs(signer.pubkey()),
            r(config()),
            w(counter(owner)),
            w(sponsor()),
            r(tally(owner)),
        ];
        accounts.extend(self.commit_tail());
        self.env
            .send(self.env.ix(vec![SETTLE], accounts), &[signer])
    }

    pub fn settle(&mut self, owner: &Keypair) -> Sent {
        self.settle_as(owner, &owner.pubkey())
    }

    pub fn record_ix(&self, owner: &Address) -> Instruction {
        self.env
            .ix(vec![RECORD], vec![r(counter(owner)), w(tally(owner))])
    }

    pub fn record(&mut self, owner: &Address) -> Sent {
        self.env.send_payer(self.record_ix(owner))
    }

    pub fn checkpoint_as(&mut self, admin: &Keypair, owner: &Address) -> Sent {
        let mut accounts = vec![
            rs(admin.pubkey()),
            r(config()),
            w(counter(owner)),
            w(sponsor()),
        ];
        accounts.extend(self.commit_tail());
        self.env
            .send(self.env.ix(vec![CHECKPOINT], accounts), &[admin])
    }

    pub fn release(&mut self, owner: &Keypair) -> Sent {
        let key = owner.pubkey();
        let mut accounts = vec![rs(key), r(config()), w(counter(&key)), w(sponsor())];
        accounts.extend(self.commit_tail());
        self.env
            .send(self.env.ix(vec![RELEASE], accounts), &[owner])
    }

    /// `Exit` signed by `signer` for `owner`'s counter.
    pub fn exit_as(&mut self, signer: &Keypair, owner: &Address) -> Sent {
        let mut accounts = vec![
            rs(signer.pubkey()),
            r(config()),
            w(counter(owner)),
            w(sponsor()),
            r(tally(owner)),
        ];
        accounts.extend(self.commit_tail());
        self.env.send(self.env.ix(vec![EXIT], accounts), &[signer])
    }

    pub fn exit(&mut self, owner: &Keypair) -> Sent {
        self.exit_as(owner, &owner.pubkey())
    }

    pub fn resend_as(&mut self, admin: &Keypair, owner: &Address) -> Sent {
        let mut accounts = vec![
            rs(admin.pubkey()),
            r(config()),
            w(sponsor()),
            r(counter(owner)),
            r(tally(owner)),
        ];
        accounts.extend(self.commit_tail());
        self.env.send(self.env.ix(vec![RESEND], accounts), &[admin])
    }

    pub fn close(&mut self, owner: &Keypair) -> Sent {
        let key = owner.pubkey();
        let accounts = vec![ws(key), w(counter(&key)), w(tally(&key))];
        self.env.send(self.env.ix(vec![CLOSE], accounts), &[owner])
    }

    pub fn open_session(
        &mut self,
        owner: &Keypair,
        key: &Address,
        expires_at: i64,
        actions: u8,
    ) -> Sent {
        let o = owner.pubkey();
        let mut data = vec![OPEN_SESSION];
        data.extend_from_slice(key.as_ref());
        data.extend_from_slice(&expires_at.to_le_bytes());
        data.push(actions);
        let accounts = vec![ws(o), w(session(&o, key)), r(SYSTEM)];
        self.env.send(self.env.ix(data, accounts), &[owner])
    }

    pub fn close_session(&mut self, owner: &Keypair, key: &Address) -> Sent {
        let o = owner.pubkey();
        let accounts = vec![ws(o), w(session(&o, key))];
        self.env
            .send(self.env.ix(vec![CLOSE_SESSION], accounts), &[owner])
    }

    pub fn close_board_as(&mut self, admin: &Keypair) -> Sent {
        let accounts = vec![
            ws(admin.pubkey()),
            r(config()),
            w(sponsor()),
            w(board_at(&self.board_nonce())),
            w(MAGIC_VAULT),
            r(MAGIC_PROGRAM),
        ];
        self.env
            .send(self.env.ix(vec![CLOSE_BOARD], accounts), &[admin])
    }

    pub fn count(&self, owner: &Address) -> u64 {
        self.env.get::<Counter>(&counter(owner)).count
    }

    pub fn recorded(&self, owner: &Address) -> u64 {
        self.env.get::<Tally>(&tally(owner)).recorded
    }
}
