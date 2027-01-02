// SPDX-License-Identifier: Apache-2.0
// A random world of servers that take writes in turn, die, start again, move, refuse and are set up anew, played to the rules for
// several servers. After every step it checks what must hold whatever happened, and now and then it lets the world rest and checks
// that the client found its way. The traces of the kit show single rules; this shows that no order of events leaves them.
import { knownAddress, type CallAsk, type GroupCall, type GroupServer } from '../../src/groups/group-server.ts';
import { GroupRules, isNow, type Decision, type Route } from '../../src/groups/rules.ts';
import { GROUP_TIMERS } from '../../src/groups/timers.ts';
import { addressKey, type ServerAddress } from '../../src/protocol/address.ts';
import type { GroupMember, ServerReport } from '../../src/protocol/server-group.ts';
import { groupId } from './group-traces.ts';

/** Numbers from 0 up to 1 by a seed (mulberry32), so that a world that failed is played again. */
export function seeded(seed: number): () => number {
  let state = seed >>> 0;
  return () => {
    state = (state + 0x6d2b79f5) >>> 0;
    let mixed = Math.imul(state ^ (state >>> 15), state | 1);
    mixed = (mixed + Math.imul(mixed ^ (mixed >>> 7), mixed | 61)) ^ mixed;
    return ((mixed ^ (mixed >>> 14)) >>> 0) / 4_294_967_296;
  };
}

interface Machine {
  readonly id: string;
  address: ServerAddress;
  alive: boolean;
  /** Whether it accepts connections and answers nothing on them, as a process that was stopped. */
  silent: boolean;
  refuses: boolean;
  /** Whether its places are taken, whether it has no database for a call, and whether it names itself in what it tells. */
  full: boolean;
  lacks: boolean;
  names: boolean;
  /** The group it tells of, 0 when it tells of none. */
  group: number;
  /** How often it started, and the start that runs, as no other machine names one. */
  starts: number;
  instance: number;
  number: bigint;
  epoch: bigint;
  /** What it last told, `null` when that changed. */
  told: ServerReport | null;
  /** Whether it hears of the others: it knows the newest epoch, and who takes writes. */
  hears: boolean;
}

interface Opening {
  readonly route: Route;
  readonly call: GroupCall | null;
  readonly at: number;
  /** When a client without watches finds its server silent, `null` for an opening that only ends. */
  readonly silentAt: number | null;
}

const WELL = { alive: true, silent: false, refuses: false, full: false, lacks: false, names: true, hears: true, group: 1 } as const;

export class GroupWorld {
  readonly #random: () => number;
  readonly #rules: GroupRules;
  readonly #watches: boolean;
  readonly #machines: Machine[] = [];
  readonly #given: ServerAddress[] = [];
  /** A given address that leads to one machine or another. */
  readonly #vip: ServerAddress = { host: 'vip.test', port: 1 };
  #vipLeadsTo = 0;
  #openings: Opening[] = [];
  readonly #watchesOpen = new Map<GroupServer, Machine>();
  readonly #calls = new Map<GroupCall, number>();
  /** The calls that have their connection, whose work runs. */
  readonly #atWork: GroupCall[] = [];
  readonly #lastCheck = new Map<GroupServer, number>();
  /** The last report of starts that ended, which a connection that nobody read until now may still hold, and every start the client heard. */
  readonly #unread: {
    readonly machine: Machine;
    readonly starts: number;
    readonly address: ServerAddress;
    readonly report: ServerReport;
  }[] = [];
  readonly #heard = new Set<string>();
  #writer = 0;
  #epoch = 1n;
  /** The version of the list: its number, which a group set up again starts anew, and a part no other list has. */
  #revision = 1;
  #lists = 0;
  #ports = 100;
  /** Whether every server that answers does so at once. */
  #calm = false;
  #instances = 0;
  #now = 0;
  steps = 0;
  /** How often a call got a server, and how often the world came to rest with the client at its end. */
  answered = 0;
  rested = 0;

  constructor(seed: number) {
    this.#random = seeded(seed);
    this.#watches = this.#random() < 0.75;
    const count = 1 + this.#below(4);
    for (let i = 0; i < count; i++) {
      this.#machines.push(this.#machine(`s${i}`));
    }
    for (const machine of this.#machines) {
      if (this.#random() < 0.6) {
        this.#given.push(machine.address);
      }
    }
    if (this.#given.length === 0 || this.#random() < 0.3) {
      this.#given.push(this.#vip);
    }
    const group = this.#random() < 0.3 ? groupId(1) : null;
    this.#rules = new GroupRules({ given: this.#given, group, watches: this.#watches, random: this.#random });
    this.#rules.start(0);
    this.#act();
  }

  #machine(id: string): Machine {
    const address = { host: `${id}.test`, port: this.#ports++ };
    const instance = this.#instances++;
    const starts = 0;
    return { id, address, ...WELL, starts, instance, number: 0n, epoch: this.#epoch, told: null };
  }

  #below(count: number): number {
    return Math.floor(this.#random() * count);
  }

  #one<T>(of: readonly T[]): T {
    const one = of[this.#below(of.length)];
    if (one === undefined) {
      throw new Error('Nothing to choose from.');
    }
    return one;
  }

  /** The machine reached at an address, `null` when nothing answers there. */
  #reached(address: ServerAddress): Machine | null {
    const key = addressKey(address);
    const machine =
      key === addressKey(this.#vip)
        ? this.#machines[this.#vipLeadsTo % this.#machines.length]
        : this.#machines.find((m) => addressKey(m.address) === key);
    return machine?.alive === true ? machine : null;
  }

  #report(machine: Machine): ServerReport {
    if (machine.told !== null) {
      return machine.told;
    }
    const writer = this.#machines[this.#writer];
    const takesWrites = machine === writer;
    if (machine.hears) {
      machine.epoch = this.#epoch;
    }
    const servers: GroupMember[] = this.#machines.map(({ id, address }) => ({ id, ...address, fingerprint: null }));
    const member = (of: Machine | undefined): GroupMember | null => servers.find(({ id }) => id === of?.id) ?? null;
    machine.told = {
      groupId: groupId(machine.group),
      instance: String(machine.instance),
      number: ++machine.number,
      epoch: machine.epoch,
      revision: this.#revision.toString(16).padStart(16, '0') + this.#lists.toString(16).padStart(16, '0'),
      takesWrites,
      servesCurrentReads: machine.hears,
      servesStaleReads: true,
      answersOutcomes: true,
      stalenessMs: machine.hears ? 0 : null,
      reason: '',
      self: machine.names ? member(machine) : null,
      writable: takesWrites && machine.names ? member(machine) : machine.hears && writer?.alive === true ? member(writer) : null,
      servers,
    };
    return machine.told;
  }

  /** Carries out what the rules decided. */
  #act(): void {
    for (const decision of this.#rules.take()) {
      this.#carryOut(decision);
    }
  }

  #carryOut(decision: Decision): void {
    switch (decision.do) {
      case 'check': {
        const last = this.#lastCheck.get(decision.server);
        this.#must(last === undefined || this.#now - last >= GROUP_TIMERS.checkGapMs, `${decision.server.name} is checked too soon`);
        this.#lastCheck.set(decision.server, this.#now);
        this.#watchesOpen.delete(decision.server);
        this.#open({ ...decision, through: false }, null);
        if (!this.#watches) {
          const beside = this.#rules.servers.filter(({ check }) => check !== null && check !== decision.check);
          const young = beside.some((server) => this.#now - (this.#lastCheck.get(server) ?? 0) < GROUP_TIMERS.nextCheckMs);
          this.#must(!young, 'a check began beside one that has run for less than a second');
        }
        break;
      }
      case 'closeCheck':
        this.#must(!this.#watches && decision.server.check === null, `the check of ${decision.server.name} was closed and goes on`);
        this.#must(this.#calls.size === 0, 'a check was closed while a call has no connection');
        this.#openings = this.#openings.filter(({ route }) => route.check === null || route.server !== decision.server);
        break;
      case 'probeShort': {
        const { server } = decision;
        this.#must(this.#watches, `${server.name} was asked as one that another took over from, though nothing has a watch`);
        this.#must(server !== this.#rules.writable, `${server.name} takes writes and was asked as one that another took over from`);
        this.#must(server.state === 'Up' || server.state === 'Suspect', `${server.name} is ${server.state} and was asked all the same`);
        break;
      }
      case 'forget':
        this.#watchesOpen.delete(decision.server);
        break;
      case 'answer':
        if (typeof decision.answer !== 'string' && 'server' in decision.answer) {
          const { server } = decision.answer;
          const paused = [...decision.call.pausedOn].some(([one, until]) => isNow(one) === server && until > this.#now);
          // The client of a server that is alone sends nothing again.
          this.#must(!paused || this.#rules.alone, `a call asks ${server.name} again before its pause is over`);
          this.answered++;
          this.#openings = this.#openings.filter(({ call }) => call !== decision.call);
          this.#open({ ...decision.answer, check: null }, decision.call);
        } else if (typeof decision.answer !== 'string') {
          this.#calls.delete(decision.call);
          this.#openings = this.#openings.filter(({ call }) => call !== decision.call);
        }
        break;
      case 'closeIdle':
      case 'closeCarrying':
      case 'ping':
      case 'probe':
      case 'changed':
        break;
    }
  }

  #open(route: Route, call: GroupCall | null): void {
    const slow = this.#random() < 0.1 && !this.#calm;
    const silent = this.#reached(route.address)?.silent === true;
    const at = this.#now + (silent ? 30_000 : 1 + this.#below(slow ? 6_000 : 30));
    const asksFor = call !== null && !route.through && !this.#watches && !this.#rules.alone;
    this.#openings.push({ route, call, at, silentAt: asksFor ? this.#now + GROUP_TIMERS.nextCheckMs : null });
  }

  /** A call's opening took as long as the next check waits: it goes on as its server's check, and the call looks elsewhere. */
  #tookLong(late: Opening): void {
    const { route, call, at } = late;
    this.#openings = this.#openings.filter((other) => other !== late);
    const waits = (): boolean => call?.given?.server === route.server && call.given.address === route.address;
    if (call === null || !this.#calls.has(call) || !waits()) {
      // The call has moved and gave it up.
      return;
    }
    const check = this.#rules.silent(this.#now, route, new Error('answered nothing'), call);
    if (check !== null) {
      this.#lastCheck.set(route.server, this.#now - GROUP_TIMERS.nextCheckMs);
      this.#openings.push({ route: { ...route, check }, call: null, at, silentAt: null });
    }
    this.#act();
    this.#check();
    this.#must(!waits(), `a call still waits for ${route.server.name}, which is silent`);
  }

  #opened({ route, call }: Opening): void {
    const machine = this.#reached(route.address);
    if (machine === null || machine.silent) {
      this.#rules.notOpened(this.#now, route, new Error('nothing answers'), call);
      return;
    }
    if (machine.refuses) {
      this.#rules.refused(this.#now, route, 'credentials', new Error('refused'), call);
      return;
    }
    if (machine.full) {
      this.#rules.busy(this.#now, route, new Error('full'), call);
      return;
    }
    if (machine.lacks && call !== null) {
      this.#rules.declined(this.#now, route, new Error('no such database'), call);
      return;
    }
    const server = this.#rules.report(this.#now, route, machine.group === 0 ? null : this.#report(machine));
    if (server !== null && !route.through) {
      // Over a connection that is carried on the client takes no report, so it does not hear of the start there.
      this.#heard.add(String(machine.instance));
    }
    if (route.check !== null) {
      if (server !== null && this.#watches) {
        this.#watchesOpen.set(server, machine);
      }
    } else if (call !== null && this.#calls.has(call) && server !== null && server === call.given?.server) {
      this.#rules.left(this.#now, call);
      this.#calls.delete(call);
      this.#atWork.push(call);
    } else if (call !== null && this.#calls.has(call) && this.#openings.every((opening) => opening.call !== call) && call.given !== null) {
      this.#rules.notOpened(this.#now, route, new Error('another server answered'), call);
    }
  }

  /** The time passes, to the next thing that happens or by `most`. */
  #pass(most: number): void {
    const until = this.#now + most;
    for (;;) {
      const opening = this.#openings.reduce<Opening | null>((a, b) => (a === null || b.at < a.at ? b : a), null);
      const silentAt = Math.min(...this.#openings.map((one) => one.silentAt ?? Number.POSITIVE_INFINITY));
      const next = Math.min(opening?.at ?? Number.POSITIVE_INFINITY, silentAt, this.#rules.due ?? Number.POSITIVE_INFINITY);
      if (next > until) {
        break;
      }
      this.#must(next >= this.#now, `a timer is due at ${next}, before now, ${this.#now}`);
      this.#now = Math.max(this.#now, next);
      this.#rules.advance(this.#now);
      this.#act();
      this.#check();
      for (const late of this.#openings.filter((one) => one.silentAt !== null && one.silentAt <= this.#now)) {
        if (this.#openings.includes(late)) {
          this.#tookLong(late);
        }
      }
      if (opening !== null && opening.at <= this.#now && this.#openings.includes(opening)) {
        this.#openings = this.#openings.filter((other) => other !== opening);
        this.#opened(opening);
        this.#act();
        this.#check();
      }
    }
    this.#now = until;
    this.#rules.advance(this.#now);
    this.#act();
    this.#check();
  }

  /** One thing happens, and the client learns of it as it would. */
  step(): void {
    this.steps++;
    if (this.#atWork.length > 0 && this.#random() < 0.3) {
      this.#attemptEnded();
      this.#act();
      this.#check();
    }
    const what = this.#random();
    const machine = this.#one(this.#machines);
    if (what < 0.3) {
      this.#pass(this.#below(this.#random() < 0.2 ? 12_000 : 400));
    } else if (what < 0.32) {
      this.#readLate();
    } else if (what < 0.5) {
      this.#call();
    } else if (what < 0.62) {
      this.#push(machine);
    } else if (what < 0.67) {
      if (!this.#watches && this.#random() < 0.5) {
        machine.silent = !machine.silent;
      } else {
        this.#kill(machine);
      }
    } else if (what < 0.74) {
      // A connection told of its start when it opened, so the client has heard of each start that it may hear of late.
      if (machine.told !== null && this.#heard.has(machine.told.instance)) {
        this.#unread.push({ machine, starts: machine.starts, address: machine.address, report: machine.told });
      }
      machine.starts++;
      machine.alive = true;
      machine.instance = this.#instances++;
      machine.number = 0n;
      machine.told = null;
    } else if (what < 0.8) {
      this.#takeOver();
    } else if (what < 0.815) {
      machine.refuses = !machine.refuses;
    } else if (what < 0.823) {
      machine.full = !machine.full;
    } else if (what < 0.828) {
      machine.lacks = !machine.lacks;
    } else if (what < 0.833) {
      machine.names = !machine.names;
      machine.told = null;
    } else if (what < 0.84) {
      machine.group = this.#one([0, 1, 1, 2]);
      machine.told = null;
    } else if (what < 0.86) {
      machine.hears = !machine.hears;
      machine.told = null;
    } else if (what < 0.89) {
      this.#changeList();
    } else if (what < 0.91) {
      this.#vipLeadsTo++;
      this.#drop((watched) => addressKey(watched.address) === addressKey(this.#vip));
    } else if (what < 0.915) {
      // The group is set up again under its id, and its numbers start low.
      this.#epoch = 1n;
      this.#revision = 1;
      this.#lists++;
      this.#tellNew();
    } else if (what < 0.95) {
      const [watched] = this.#watchesOpen;
      if (watched !== undefined) {
        this.#watchesOpen.delete(watched[0]);
        this.#rules.watchEnded(this.#now, watched[0], this.#random() < 0.5);
      }
    } else if (what < 0.98) {
      const server = this.#one(this.#rules.servers);
      this.#rules.ended(this.#now, server, new Error('ended'));
    } else {
      this.#rest();
    }
    this.#act();
    this.#check();
  }

  /** The work of a call ended, for good or so that another attempt follows, unless the number or the time of those is over. */
  #attemptEnded(): void {
    const [call] = this.#atWork.splice(this.#below(this.#atWork.length), 1);
    if (call === undefined || this.#random() < 0.3) {
      return;
    }
    const { counted, until } = call.attempts;
    const next = this.#one(['again', 'changed', 'uncounted', 'onWritable'] as const);
    const pauseMs = this.#rules.attemptEnded(this.#now, call, next);
    const over = next === 'again' ? counted === GROUP_TIMERS.attempts - 1 : next === 'changed' && until !== null && until <= this.#now;
    this.#must((pauseMs === null) === over, `after ${next} the next attempt waits ${String(pauseMs)} ms, ${counted} counted`);
    if (pauseMs === null) {
      return;
    }
    this.#must(pauseMs >= 0 && pauseMs <= GROUP_TIMERS.pauseMostMs, `a pause of ${pauseMs} ms`);
    const another = this.#rules.choose(this.#now, call.ask, [this.#random(), this.#random()], [], call);
    const row = another.attempts.until;
    this.#must(row === null || another.deadline === row, 'an attempt in a row has more time than the row');
    if (typeof another.answer === 'string' || (another.answer !== null && 'server' in another.answer)) {
      this.#calls.set(another, this.#now);
    }
  }

  #call(): void {
    const reads = this.#one([null, 'prefer-writable', 'read-only', 'prefer-read-only', 'nearest'] as const);
    const ask: CallAsk = { reads, stalenessMs: this.#random() < 0.5 ? null : 5_000, after: null, database: 'shop' };
    const failedOn = this.#rules.servers.filter(() => this.#random() < 0.1);
    const call = this.#rules.choose(this.#now, ask, [this.#random(), this.#random()], failedOn);
    if (typeof call.answer === 'string' || (call.answer !== null && 'server' in call.answer)) {
      this.#calls.set(call, this.#now);
    }
  }

  #push(machine: Machine): void {
    if (this.#random() < 0.5) {
      machine.told = null;
    }
    for (const [server, watched] of [...this.#watchesOpen]) {
      if (watched === machine && machine.alive && machine.group !== 0) {
        this.#heard.add(String(machine.instance));
        this.#rules.report(this.#now, { server, address: server.address, check: null, through: false }, this.#report(machine));
        // As the client does, after each of them: the next may change what this one decided on.
        this.#act();
      }
    }
  }

  /** A connection that sat idle since its server ended brings what that told last, whether the client knew that start or not. */
  #readLate(): void {
    const [late] = this.#unread.splice(this.#below(this.#unread.length), 1);
    const server = this.#rules.servers.find(({ id }) => id === late?.machine.id);
    // The client remembers the last four starts that another replaced.
    if (late === undefined || server === undefined || late.machine.starts - late.starts > 4) {
      return;
    }
    const address = knownAddress(late.address, this.#given.includes(late.address));
    this.#rules.report(this.#now, { server, address, check: null, through: false }, late.report);
  }

  #kill(machine: Machine): void {
    machine.alive = false;
    this.#drop((_, watched) => watched === machine);
  }

  /** Watches end without a word, some at once and some when their server does not answer a Ping. */
  #drop(which: (server: GroupServer, machine: Machine) => boolean): void {
    for (const [server, machine] of [...this.#watchesOpen]) {
      if (which(server, machine)) {
        this.#watchesOpen.delete(server);
        this.#rules.watchEnded(this.#now, server, this.#random() < 0.5);
      }
    }
  }

  #takeOver(): void {
    this.#writer = this.#below(this.#machines.length);
    this.#epoch++;
    const writer = this.#machines[this.#writer];
    if (writer !== undefined) {
      writer.hears = true;
    }
    this.#tellNew();
  }

  #tellNew(): void {
    for (const machine of this.#machines) {
      machine.told = null;
      this.#push(machine);
    }
  }

  #changeList(): void {
    const writer = this.#machines[this.#writer];
    if (this.#random() < 0.4 && this.#machines.length > 1) {
      const gone = this.#one(this.#machines.filter((machine) => machine !== writer));
      this.#kill(gone);
      this.#machines.splice(this.#machines.indexOf(gone), 1);
    } else if (this.#random() < 0.5 && this.#machines.length < 6) {
      this.#machines.push(this.#machine(`n${this.#ports}`));
    } else {
      const moved = this.#one(this.#machines);
      this.#kill(moved);
      moved.alive = true;
      moved.address = { ...moved.address, port: this.#ports++ };
    }
    this.#writer = Math.max(0, writer === undefined ? 0 : this.#machines.indexOf(writer));
    this.#revision++;
    this.#lists++;
    this.#tellNew();
  }

  /** Every machine is well and says the same, and after a while the client knows it. */
  #rest(): void {
    for (const machine of this.#machines) {
      Object.assign(machine, WELL);
    }
    this.#tellNew();
    this.#act();
    this.#check();
    // The list and then the epoch may start again, two heartbeats each, behind checks that wait and that take long.
    this.#pass(120_000);
    const writer = this.#machines[this.#writer];
    const gives = this.#given.map((address) => this.#reached(address)).some((machine) => machine !== null);
    if (!this.#watches && gives && !this.#rules.alone && this.#rules.group === groupId(1) && writer !== undefined) {
      // Epochs that start again are believed after two heartbeats, whatever is asked meanwhile.
      if (this.#rules.epoch <= this.#epoch) {
        this.#writesBeside(writer);
      }
      return;
    }
    if (
      this.#rules.group !== groupId(1) ||
      this.#rules.alone ||
      !this.#watches ||
      (!gives && this.#watchesOpen.size === 0) ||
      writer === undefined
    ) {
      return;
    }
    this.rested++;
    const known = this.#rules.servers.map(
      ({ id, address, state, report }) =>
        `${id ?? '?'} at ${address.key} is ${state} and told ${report?.takesWrites === true ? 'that it takes writes in ' : ''}epoch ${report?.epoch ?? '-'}`,
    );
    const names = `${known.join(', ')}, by epoch ${this.#rules.epoch}`;
    this.#must(this.#rules.writable?.id === writer.id, `at rest ${writer.id} takes writes, and the client knows ${names}`);
    for (const machine of this.#machines) {
      const server = this.#rules.servers.find(({ id }) => id === machine.id);
      this.#must(server?.state === 'Up', `at rest ${machine.id} works, and the client knows ${names}`);
    }
    this.#must(this.#calls.size === 0, 'at rest a call still waits');
  }

  /** Without watches, a server that is silent holds a write back for its second and no longer. */
  #writesBeside(writer: Machine): void {
    const others = this.#machines.filter((machine) => machine !== writer);
    const silent = others.length > 0 && this.#random() < 0.6 ? this.#one(others) : null;
    // One address of a server is asked at a time, so the writer is not to be one that is also asked where the silent one answers.
    const reached = this.#rules.servers.map(({ addresses }) => addresses.map((address) => this.#reached(address)));
    if (silent !== null) {
      silent.silent = reached.some((by) => by.includes(writer)) && !reached.some((by) => by.includes(writer) && by.includes(silent));
    }
    this.#calm = true;
    this.rested++;
    const ask: CallAsk = { reads: null, stalenessMs: null, after: null, database: 'shop' };
    const call = this.#rules.choose(this.#now, ask, [this.#random(), this.#random()]);
    this.#calls.set(call, this.#now);
    this.#act();
    this.#check();
    this.#pass(3_000);
    const { answer } = call;
    const states = this.#rules.servers.map(({ name, state, silent: is }) => `${name} ${state}${is ? ' and silent' : ''}`).join(', ');
    const failure = answer !== null && typeof answer === 'object' && 'failure' in answer ? answer.failure.code : 'nothing';
    this.#must(
      !this.#calls.has(call) && failure === 'nothing',
      `a write to ${writer.id} has ${failure} after 3 s beside ${silent?.id ?? 'none'} that is silent: ${states}`,
    );
    this.#calm = false;
  }

  /** What holds after every event, whatever it was. */
  #check(): void {
    const rules = this.#rules;
    this.#must(rules.take().length === 0, 'decisions were left');
    rules.advance(this.#now);
    this.#must(rules.take().length === 0, 'the same moment decided something more');
    this.#must(rules.due === null || rules.due > this.#now, 'a timer that is due was left');
    const keys = rules.servers.flatMap((server) => server.addresses.filter(({ given }) => given).map(({ key }) => key));
    this.#must(new Set(keys).size === keys.length && keys.length === this.#given.length, `the given addresses are ${keys.join(', ')}`);
    const ids = rules.servers.flatMap(({ id }) => (id === null ? [] : [id]));
    this.#must(new Set(ids).size === ids.length, `the ids are ${ids.join(', ')}`);
    const { writable } = rules;
    this.#must(writable === null || (writable.state === 'Up' && writable.report?.takesWrites === true), 'the writable takes no writes');
    const claims = rules.servers.filter(
      ({ state, report }) => state === 'Up' && report?.takesWrites === true && report.epoch === rules.epoch,
    );
    this.#must(claims.length === 0 || writable !== null, 'a server that takes writes in the highest epoch is not believed');
    for (const server of rules.servers) {
      const { address, addresses, state, check, checkDue, pingDue, pooled } = server;
      this.#must(addresses.includes(address), `${server.name} is asked at an address it has not`);
      this.#must(addresses.filter(({ given }) => !given).length <= 1, `${server.name} has two told addresses`);
      this.#must(!(pooled && (state === 'Down' || state === 'Refused')), `${server.name} is ${state} with idle connections`);
      this.#must(checkDue === null || checkDue - this.#now <= GROUP_TIMERS.downMostMs, `${server.name} is checked too late`);
      if (this.#watches && !rules.alone) {
        this.#must(check !== null || checkDue !== null || pingDue !== null, `${server.name} is neither watched nor checked`);
        this.#must(state !== 'Down' || check !== null || checkDue !== null, `${server.name} is Down for good`);
        this.#must(pingDue === null || state === 'Up', `${server.name} is ${state} and watched`);
      }
    }
    if (!this.#watches && this.#calls.size === 0) {
      const running = rules.servers.filter(({ check }) => check !== null).map(({ name }) => name);
      this.#must(running.length === 0, `${running.join(', ')} is checked, and no call needs it`);
    }
    for (const [call, began] of this.#calls) {
      this.#must(this.#now <= began + 2 * GROUP_TIMERS.selectMs, 'a call waits too long');
      this.#must(call.answer !== null, 'a call has no answer');
      if (call.answer === 'wait' && ![...call.pausedOn.keys()].some((paused) => isNow(paused) === writable)) {
        this.#must(call.ask.reads !== null || writable === null, 'a write waits though a server takes writes');
        this.#must(call.ask.reads !== 'nearest' || writable === null, 'a read that may go anywhere waits though a server takes writes');
      }
      const { given } = call;
      this.#must(
        given === null || (!given.server.gone && (rules.alone || given.server.state === 'Up')),
        'a call keeps a server that failed',
      );
      this.#must(rules.state !== 'Split', 'a call goes on though the group is split');
    }
  }

  #must(holds: boolean, what: string): void {
    if (!holds) {
      throw new Error(`After ${this.steps} steps, at ${this.#now} ms: ${what}.`);
    }
  }
}
