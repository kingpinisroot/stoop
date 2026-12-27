// Watches over a run: it notices when the agent goes in circles, tells it to change its strategy, stops it if that does
// not help, and questions a reply that says "finished" although nothing supports that.
// It only reads along. Whether an action may run is decided elsewhere, and nothing here ever allows one.
import { hash } from "node:crypto";
import { admits, announces, asks_back, asks_user, claims, is_question, tells_refusal } from "./claims.ts";
import { short, type Step } from "./tools.ts";

/** What became of an action. "skipped" means that it never ran, for example because another one was unusable. */
export type Fate = "done" | "failed" | "skipped" | "paused" | "declined";
export type Tried = { step: Step; result: string; fate: Fate };

type Inputs = NonNullable<Step["run"]>;
type Kind = "click" | "drag" | "scroll" | "key" | "type" | "mixed";
/** The inputs of one reply. */
type Round = {
  inputs: Inputs;
  kind: Kind;
  /** The last action, for messages. */
  last: string;
  /** It only moves the view, for example with the mouse wheel or PageDown. Doing that again and again is normal. */
  is_paging: boolean;
  /** The screen it led to, and whether that was still the one before. */
  screen?: string;
  is_same?: boolean;
};
/** What speaks against a success. `was_asked` means that the model has been asked about it already. */
type Doubt = { kind: "failed" | "unchanged"; what: string; was_asked?: boolean };

/** What the steps and screenshots so far say about the run. */
type Sight = {
  rounds: Round[];
  /** Its effect shows only on the next screenshot. */
  pending?: Round;
  screens: Set<string>;
  screen?: string;
  points: number;
  /** Steps in a row that brought nothing new. */
  stalled: number;
  level: number;
  doubt?: Doubt;
};
const copy = (sight: Sight): Sight => ({ ...sight, rounds: [...sight.rounds], screens: new Set(sight.screens) });

/** Clicks this many pixels apart are the same try. */
const NEAR = 24;

/** A step without any effect counts one point, and one more if it had none before either. So does a step that led to the
 * same screen as before. With so many points the agent has to change its strategy, gets the last hint, or is stopped. */
const CHANGE = 2, LAST = 4, STOP = 5;

const PAGING = /^((ctrl|alt)\+)?(page_?up|page_?down|home|end|up|down|left|right|space)$/i;

const ADVICE: Record<Kind, string> = {
  click: "Do not click that spot again. Use the keyboard shortcut for it, click into the window first so that it has the focus, scroll to the right place, or take another menu path. If something is still loading, use `wait`.",
  drag: "Do not drag it like that again. Check both ends, or use cut and paste, a menu entry or the keyboard instead.",
  scroll: "Probably the end is reached in this direction, or the pointer is not over the part that scrolls. Work with what is visible, or click into the scrollable area first and scroll there.",
  key: "Probably the keys go to another window or field. Click into the target first so that it has the focus, or use a button or a menu instead.",
  type: "Click into the target field first and check that it takes text and has the focus. If the text is there already, go on with the next step.",
  mixed: "Make sure that the right window has the focus and that your target is really there, then take another way: a shortcut instead of a click, or another menu path.",
};
/** Takes the place of all advice as soon as the user declined something. Any other way could be one to what they declined. */
const REFUSED = "Go on only with a part of the task that has nothing to do with what the user declined, or reply without calling `act` and say honestly what was not done. "
  + "What the user declined stays undone, do not try to reach it another way.";

export class Reliability {
  #is_question: boolean;
  /** The task only asks about the one before it. Then the reply may say what was done there. */
  #is_about_before: boolean;

  #sight: Sight = { rounds: [], screens: new Set(), points: 0, stalled: 0, level: 0 };
  /** What was known before the newest screenshot, until the model has replied to it. */
  #before: Sight | undefined;

  /** Whether a single input was carried out in this run, and whether the user declined something. */
  #has_acted = false;
  #was_declined = false;
  /** Nothing new was carried out since. Then saying what was not done is how the run should end, and claiming a step is not. */
  #is_declined = false;
  /** The screens on which that happened. */
  #declined_on = new Set<string | undefined>();
  /** There is one question per run. `#is_answer` means that the next reply answers it. */
  #was_asked = false;
  #is_answer = false;

  constructor(task: string, has_previous = false) {
    this.#is_question = is_question(task);
    this.#is_about_before = has_previous && asks_back(task);
  }

  /** The actions of one reply are through, or those of it that ran before it broke off. */
  acted(tried: Tried[]) {
    const problem = tried.find(({ fate }) => fate !== "done"), ran = tried.filter(({ step, fate }) => step.run && (fate === "done" || fate === "failed"));
    const sight = this.#sight;
    this.#before = sight.pending = undefined;
    this.#is_answer = false;
    this.#has_acted ||= ran.some(({ fate }) => fate === "done");
    if (ran.some(({ step, fate }) => fate === "done" && !is_harmless(step.run!))) this.#is_declined = false;
    if (tried.some(({ fate }) => fate === "declined")) this.#declined();
    // Then a human decided what happens. That is no failure, and no reason to look for another way.
    if (problem?.fate === "declined" || problem?.fate === "paused") return void (sight.doubt = undefined);
    const inputs = ran.flatMap(({ step }) => step.run!), kinds = new Set(ran.map(({ step }) => kind(step)));
    const is_paging = pages(inputs);
    if (problem) sight.doubt = { kind: "failed", what: `${problem.step.label}: ${problem.result}` };
    // Neither waiting nor scrolling makes up for something that did not work before.
    else if (!is_paging) sight.doubt = undefined;
    if (!inputs.length) return;
    const { step, result, fate } = ran.at(-1)!;
    sight.pending = { inputs, is_paging, kind: kinds.size === 1 ? [...kinds][0] : "mixed", last: fate === "done" ? step.label : `${step.label}: ${result}` };
  }

  /** From here on it counts what the agent makes of the no, not what went wrong before. But that is so only once per
   * screen: an agent that keeps asking there, with steps without effect in between, still gets stopped. */
  #declined() {
    this.#was_declined = this.#is_declined = true;
    if (!this.#declined_on.has(this.#sight.screen)) this.#sight.points = this.#sight.stalled = this.#sight.level = 0;
    this.#declined_on.add(this.#sight.screen);
  }

  /** The user had the desktop in between, so nothing from before says anything about the agent. */
  interrupted() {
    this.#before = undefined;
    this.#sight = { rounds: [], screens: this.#sight.screens, points: 0, stalled: 0, level: 0 };
  }

  /**
   * The next screenshot shows what the last step did. Returns a hint for the model, or why the run has to stop.
   * If the model could not reply to a screenshot, the newer one takes its place, and the step is judged again by that.
   */
  saw(picture: string): { hint?: string; stuck?: string } {
    if (this.#before) this.#sight = this.#before;
    this.#before = copy(this.#sight);
    const sight = this.#sight, { pending } = sight;
    const screen = hash("sha1", picture), is_same = screen === sight.screen, is_new = !sight.screens.has(screen);
    sight.pending = undefined;
    sight.screen = screen;
    sight.screens.add(screen);
    if (is_new) sight.points = sight.stalled = sight.level = 0;
    if (!is_same && sight.doubt?.kind === "unchanged") sight.doubt = undefined;
    if (!pending) return {};

    const round = { ...pending, screen, is_same };
    const is_repeated = sight.rounds.some((other) => other.screen === screen && other.is_same === is_same && alike(other, round));
    sight.rounds.push(round);
    if (is_same && !round.is_paging) sight.doubt ??= { kind: "unchanged", what: round.last };
    // A new screen is progress. An old one that this step had not led to yet is neither progress nor a circle.
    if (!is_same && !is_repeated) return this.#repetition(round);

    sight.stalled++;
    sight.points += Number(is_same) + Number(is_repeated);
    // One level at a time, so nobody is stopped without both hints.
    sight.level = Math.min(sight.level + 1, sight.points >= STOP ? 3 : sight.points >= LAST ? 2 : sight.points >= CHANGE ? 1 : 0);
    switch (sight.level) {
      case 0: return this.#repetition(round);
      case 1: return is_same
        ? this.#hint(`${sight.stalled} steps have brought nothing. Change your strategy now instead of repeating them.`, ADVICE[round.kind])
        : this.#hint("You are going in circles: the same actions keep leading back to the same screens.", "Break this cycle now and take a different way to the goal, or finish with what you know.");
      case 2: return this.#hint(`This is the last hint: ${sight.stalled} steps without any progress, although you were told to change your strategy.`,
        "Do something fundamentally different now, or reply without calling `act` and say honestly what could not be done.", "One more step without progress ends this run.");
      default: return {
        stuck: `Gave up after ${sight.stalled} steps without progress: ${is_same ? "the screen did not change anymore" : "the same actions kept leading back to the same screens"}, `
          + `and another strategy did not help either. The last one: ${round.last}`,
      };
    }
  }

  /**
   * A reply without actions ends the run. If something speaks against it, the model is asked once per run, unless
   * `is_last` says that there is no step left. After that, a statement that is known to be wrong is no success.
   */
  finish(text: string, is_last = false): { done: boolean; text: string } | { question: string } {
    this.#before = undefined;
    const { doubt, level } = this.#sight, claimed = this.#invented(text);
    // Admitting one thing does not prove another one that never happened. But if something went wrong, it is no success anyway.
    if (!announces(text) && admits(text) && (doubt || !claimed)) return { done: !doubt && (this.#is_declined || !this.#is_answer && !level), text };
    const objection = this.#objection(text, claimed);
    if (!objection) return { done: true, text };
    if (this.#was_asked || is_last) return objection.wrong ? { done: false, text: `${objection.wrong}: ${short(text, 300)}` } : { done: true, text };
    this.#was_asked = this.#is_answer = true;
    if (doubt) doubt.was_asked = true;
    const next = this.#was_declined
      ? `${REFUSED} Such a reply tells the user only what was really carried out and what the screen confirms, including what they declined.`
      : "Either call `act` now and do what is missing, or reply without `act` and tell the user only what the screen confirms, including what did not work or was not done.";
    return { question: `This does not count as finished yet: ${objection.why} Look at the newest screenshot. ${next} That reply is then the final one, so it must make sense on its own.` };
  }

  /** The sentence that claims a step although no input was carried out at all, or none since the user declined one. Who also tells
   * what was declined may name the steps from before. */
  #invented(text: string): string | undefined {
    if (this.#is_declined ? (this.#has_acted || this.#is_about_before) && tells_refusal(text) : this.#has_acted) return undefined;
    return claims(text);
  }

  /** What speaks against a last reply. `wrong` is for the user, and only there if the reply cannot be true. */
  #objection(text: string, claimed?: string): { why: string; wrong?: string } | undefined {
    const announced = announces(text), { doubt } = this.#sight;
    if (announced) return {
      why: `your reply only announces a step (${short(announced, 200)}), but it does not call \`act\`, so nothing happened.`,
      wrong: "The model only announced a step and did not carry it out",
    };
    if (doubt && !doubt.was_asked && !asks_user(text)) {
      const what = short(doubt.what, 300);
      if (doubt.kind === "failed") return { why: `your last step did not work (${what}), and nothing has made up for it since.`, wrong: `The last step did not work (${what}), but the model reports a result` };
      // An answer to a question comes from what is on the screen, not from what a click did.
      if (!this.#is_question) return { why: `your last step (${what}) did not change the screen at all, so nothing shows that it worked.` };
    }
    if (claimed && this.#has_acted) return {
      why: `you say that you did something (${short(claimed, 200)}), but the user declined your last action, so it was not carried out, and nothing else was since.`,
      wrong: "The user declined the last action, but the model still claims a step",
    };
    if (claimed) return {
      why: `you say that you did something (${short(claimed, 200)}), but not a single input was carried out in this task.`,
      wrong: this.#is_about_before && !this.#is_declined ? undefined : "The model claims a step that it never carried out",
    };
  }

  /** Doing the same several times may be right as long as the screen changes. So this never leads to a stop. */
  #repetition(round: Round): { hint?: string } {
    if (round.is_paging) return {};
    const { rounds } = this.#sight, twins = rounds.filter((other) => alike(other, round)), [a, b, c, d] = rounds.slice(-4);
    if (twins.length >= 3) {
      const is_exact = twins.every(({ inputs }) => JSON.stringify(inputs) === JSON.stringify(round.inputs));
      return this.#hint(`You have done ${is_exact ? "exactly" : "almost exactly"} this ${twins.length} times now.`, "If it has not helped, do something else or finish.");
    }
    if (d && !c.is_paging && alike(a, c) && alike(b, d) && !alike(a, b)) {
      return this.#hint("You have gone back and forth between the same two steps twice now.", "If that does not bring you closer, break this cycle and take another way.");
    }
    return {};
  }

  #hint(what: string, advice: string, end = "") {
    return { hint: `${what} ${this.#was_declined ? REFUSED : advice} ${end}`.trimEnd() };
  }
}

function kind({ run = [] }: Step): Kind {
  if (run.some(([method]) => method === "input.text")) return "type";
  if (run.length !== 1) return "mixed";
  const [[method, params]] = run, { action } = params as { action?: string };
  return method === "input.key" ? "key" : action === "scroll" || action === "drag" ? action : method === "input.pointer" ? "click" : "mixed";
}

const pages = (inputs: Inputs): boolean => inputs.every(([method, params]) => {
  const { action, keys } = params as { action?: string; keys?: unknown };
  return method === "input.pointer" ? action === "scroll" : method === "input.key" && !action && PAGING.test(String(keys));
});

/** It only moves the view or lets go of something, so nothing in the task got done by it. */
const is_harmless = (inputs: Inputs): boolean => pages(inputs.filter(([method]) => method !== "input.release"));

/** Whether two rounds did the same, apart from a few pixels and from how the model named the target. */
function alike({ inputs: one }: Round, { inputs: other }: Round): boolean {
  return one.length === other.length && one.every(([method, a], i) => {
    const [method_b, b] = other[i];
    return method === method_b && JSON.stringify(a, no_spots) === JSON.stringify(b, no_spots) && near(a, b, "x", "y") && near(a, b, "to_x", "to_y");
  });
}

const no_spots = (name: string, value: unknown) => (["x", "y", "to_x", "to_y"].includes(name) ? undefined : value);

function near(a: Record<string, any>, b: Record<string, any>, x: string, y: string): boolean {
  return a[x] === undefined && b[x] === undefined || Math.hypot(a[x] - b[x], a[y] - b[y]) <= NEAR;
}
