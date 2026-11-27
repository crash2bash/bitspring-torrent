// A control with several positions (the tabs of a panel, the sections of the settings, a
// priority) has one pane of glass, which slides from the position it was in to the one that
// is chosen, as on a phone, where before each position lit up in its own place.
//
// The positions are the control's own children, the chosen one marked with the class `on`.
// The pane is put in here, under them, and follows that class; what it looks like is in
// theme.css (`[data-sliding] > .thumb`).

/** `use:slide` on the control; `use:slide={false}` for one that is to stay as it was (one of
    hundreds in a list, say, where a watcher apiece would cost more than the slide is worth). */
export function slide(control: HTMLElement, enabled = true) {
  if (!enabled) return {};

  const thumb = document.createElement("span");
  thumb.className = "thumb";
  thumb.setAttribute("aria-hidden", "true");
  control.prepend(thumb);
  // (An attribute and not a class: the control's classes are its component's to write.)
  control.dataset.sliding = "";

  /** Until it has been put somewhere it has nowhere to slide from: it just appears there. */
  let placed = false;

  function place() {
    const on = control.querySelector<HTMLElement>(":scope > .on");
    if (!on) {
      thumb.style.opacity = "0";
      placed = false;
      return;
    }
    if (!placed) thumb.style.transition = "none";
    thumb.style.opacity = "1";
    thumb.style.width = `${on.offsetWidth}px`;
    thumb.style.height = `${on.offsetHeight}px`;
    thumb.style.transform = `translate(${on.offsetLeft}px, ${on.offsetTop}px)`;
    if (!placed) {
      // Read back, so the place it is in is drawn before sliding is allowed again.
      void thumb.offsetWidth;
      thumb.style.transition = "";
      placed = true;
    }
  }

  // Which position is chosen, and how wide each is (a count beside a tab's name changes).
  const changes = new MutationObserver(place);
  changes.observe(control, { subtree: true, childList: true, characterData: true, attributes: true, attributeFilter: ["class"] });
  const sizes = new ResizeObserver(place);
  sizes.observe(control);
  // The app's typeface arrives after the first drawing, and every position changes width.
  void document.fonts?.ready.then(place);
  place();

  return {
    destroy() {
      changes.disconnect();
      sizes.disconnect();
      thumb.remove();
      delete control.dataset.sliding;
    },
  };
}
