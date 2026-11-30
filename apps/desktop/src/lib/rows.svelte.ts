// A long list drawn by the rows in sight only, and a few on each side of them: the rest is
// a space of the same height before and after, so the scroll bar, the scrolling and the
// place of each row are as they would be with every row there. Thousands of torrents, or
// the files of a torrent of twenty thousand, were thousands of rows each redrawn every
// second, the window stopping for most of that second.
//
// The rows are of one height, or nearly (on a phone a tree's rows take one line or two):
// what it is, with what stands between two of them, is measured from the rows drawn, so a
// phone's taller rows need saying nowhere, and what is drawn on each side of the rows in
// sight covers what a row taller than the others puts out. The list need not be what scrolls: it may lie in a panel that
// scrolls, under other things, and what is in sight is worked out from where it lies.

/** The nearest box that scrolls up and down: `el` itself, or one around it. */
function scroller(el: HTMLElement): HTMLElement {
  for (let p: HTMLElement | null = el; p; p = p.parentElement) {
    const y = getComputedStyle(p).overflowY;
    if (y === "auto" || y === "scroll") return p;
  }
  return document.scrollingElement as HTMLElement;
}

export class Rows {
  /** How far the list's top is above the top of what is seen, in pixels. */
  #above = $state(0);
  /** How much of it can be seen at once. */
  #seen = $state(typeof window === "undefined" ? 800 : window.innerHeight);
  /** From one row's top to the next one's. */
  #pitch = $state(40);
  #count: () => number;
  #spare: number;
  #list: HTMLElement | null = null;
  #box: HTMLElement | null = null;

  /** `count`: how many rows there are. `pitch`: their height until it is measured.
      `spare`: how many rows are drawn on each side of those in sight. */
  constructor(count: () => number, pitch: number, spare = 12) {
    this.#count = count;
    this.#pitch = pitch;
    this.#spare = spare;
  }

  /** The first row drawn. */
  get start(): number {
    return Math.min(this.#count(), Math.max(0, Math.floor(this.#above / this.#pitch) - this.#spare));
  }
  /** The row after the last one drawn. */
  get end(): number {
    return Math.min(this.#count(), Math.max(0, Math.ceil((this.#above + this.#seen) / this.#pitch) + this.#spare));
  }
  /** The height of the space before the first row drawn, and after the last. */
  get before(): number {
    return this.start * this.#pitch;
  }
  get after(): number {
    return Math.max(0, this.#count() - this.end) * this.#pitch;
  }

  #measure = () => {
    const list = this.#list;
    const box = this.#box;
    if (!list || !box) return;
    const rows = list.querySelectorAll<HTMLElement>(":scope > [data-row]");
    // On average over the rows drawn: on a phone some rows of a tree take two lines.
    if (rows.length >= 2) {
      const pitch = (rows[rows.length - 1].offsetTop - rows[0].offsetTop) / (rows.length - 1);
      if (pitch > 0 && Math.abs(pitch - this.#pitch) > 0.5) this.#pitch = pitch;
    }
    // Counted from the space before the first row drawn, where the rows begin (the list
    // may have room above them, or be what scrolls).
    const origin = list.querySelector<HTMLElement>(":scope > [data-space]") ?? list;
    const top = box === document.scrollingElement ? 0 : box.getBoundingClientRect().top;
    this.#above = top - origin.getBoundingClientRect().top;
    this.#seen = box === document.scrollingElement ? window.innerHeight : box.clientHeight;
  };

  /** For `{@attach}` on the list: the element the rows (marked `data-row`) and the two
      spaces are in, the first space marked `data-space`. */
  attach = (list: HTMLElement) => {
    this.#list = list;
    this.#box = scroller(list);
    const box = this.#box;
    const on = box === document.scrollingElement ? window : box;
    on.addEventListener("scroll", this.#measure, { passive: true });
    const sizes = new ResizeObserver(this.#measure);
    sizes.observe(list);
    if (box !== document.scrollingElement) sizes.observe(box);
    this.#measure();
    return () => {
      on.removeEventListener("scroll", this.#measure);
      sizes.disconnect();
      this.#list = this.#box = null;
    };
  };

  /** Brings row `index` into sight as `scrollIntoView({ block: "nearest" })` would (the
      list's scroll padding included), drawing it first if it is not drawn. `find` is how
      the row is found once it is. */
  async reveal(index: number, find: () => HTMLElement | null | undefined) {
    const box = this.#box;
    const list = this.#list;
    if (index < 0 || !box || !list) return;
    if (index < this.start + this.#spare || index >= this.end - this.#spare) {
      // Roughly there first, so that it is drawn; then exactly, as the browser places it.
      const origin = list.querySelector<HTMLElement>(":scope > [data-space]") ?? list;
      const rowTop = origin.getBoundingClientRect().top - box.getBoundingClientRect().top + box.scrollTop + index * this.#pitch;
      box.scrollTop = Math.max(0, rowTop - box.clientHeight / 2);
      this.#measure();
      await new Promise((r) => requestAnimationFrame(r));
    }
    find()?.scrollIntoView({ block: "nearest" });
  }
}
