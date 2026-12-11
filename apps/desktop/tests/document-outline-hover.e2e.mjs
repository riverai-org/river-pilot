import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { join } from 'node:path';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';
import { seedThreadOnReload } from './navigation-fixture.mjs';
import { setTheme, settleAnimations } from './theme.mjs';

async function invoke(command, args = {}) {
  const response = await browser.executeAsync(
    (command, args, done) => {
      window.__TAURI__.core.invoke(command, args).then(
        (value) => done({ value }),
        (error) => done({ error: String(error) }),
      );
    },
    command,
    args,
  );
  assert.equal(response.error, undefined, `invoke ${command}: ${response.error}`);
  return response.value;
}

async function setClearwater(mode) {
  await browser.execute(() => {
    window.localStorage.setItem('river-pilot-palette', 'clearwater');
    document.documentElement.dataset.palette = 'clearwater';
    delete document.documentElement.dataset.glass;
  });
  await setTheme(mode);
  await settleAnimations();
}

async function setPaneWidth(width) {
  await browser.execute((width) => {
    const handle = document.querySelector('[aria-label="Resize document pane"]');
    const pane = document.querySelector('.document-pane');
    const start = handle.getBoundingClientRect().left;
    const end = start + pane.getBoundingClientRect().width - width;
    handle.setPointerCapture = () => {};
    handle.hasPointerCapture = () => false;
    handle.releasePointerCapture = () => {};
    const event = (type, clientX) =>
      new PointerEvent(type, { pointerId: 1, isPrimary: true, button: 0, clientX, bubbles: true });
    handle.dispatchEvent(event('pointerdown', start));
    window.dispatchEvent(event('pointermove', end));
    window.dispatchEvent(event('pointerup', end));
  }, width);
}

/**
 * Moves the pointer between DOM targets in headless WebKitGTK (where unfocused Xvfb
 * windows do not deliver synthetic WebDriver mouseenter/mouseleave). Verifies hit-testing
 * at the destination midpoint before dispatching real mouseout/mouseover transitions.
 */
async function movePointer(fromSelector, toSelector) {
  const hit = await browser.execute(
    (fromSel, toSel) => {
      const from = fromSel ? document.querySelector(fromSel) : null;
      const to = document.querySelector(toSel);
      if (!to) throw new Error(`Missing hover destination: ${toSel}`);
      const rect = to.getBoundingClientRect();
      const x = rect.left + rect.width / 2;
      const y = rect.top + rect.height / 2;
      const under = document.elementFromPoint(x, y);
      const hitTarget = !!under && (to === under || to.contains(under));
      if (from && from !== to) {
        from.dispatchEvent(
          new MouseEvent('mouseout', { bubbles: true, relatedTarget: to, clientX: x, clientY: y }),
        );
      }
      to.dispatchEvent(
        new MouseEvent('mouseover', {
          bubbles: true,
          relatedTarget: from,
          clientX: x,
          clientY: y,
        }),
      );
      return {
        hitTarget,
        rect: { left: rect.left, top: rect.top, width: rect.width, height: rect.height },
      };
    },
    fromSelector,
    toSelector,
  );
  assert.equal(
    hit.hitTarget,
    true,
    `Expected pointer midpoint to hit ${toSelector}: ${JSON.stringify(hit)}`,
  );
}

async function saveShot(name) {
  if (process.env.RIVER_PILOT_TEST_RESULTS) {
    await browser.saveScreenshot(join(process.env.RIVER_PILOT_TEST_RESULTS, `${name}.png`));
  }
}

const PLAN_MARKDOWN = `# Plan Outline Hover Preview

## 1. Context & Goals

When reading a long implementation plan in River Pilot, collapsing the left Outline rail gives the document body extra breathing room without losing fast heading navigation.

### 1.1 Reference Interaction

Hovering the collapsed rail button reveals a floating outline preview card anchored directly underneath, while swapping the rail glyph to a pin icon so clicking immediately docks the full side panel.

### 1.2 Pointer Bridge & Delay

An invisible bridge spans the vertical gap between the pin button and the floating outline popover. Leaving both surfaces starts a 100 ms grace delay before animating out over 150 ms.

## 2. Layout & Clipping Safety

The floating outline popover portals to \`document.body\` with viewport clamping so \`overflow: hidden\` on the workspace pane never clips its shadow or entries.

### 2.1 Theme Contrast

Clearwater light and dark themes separate the floating popover with crisp borders, theme-tuned surfaces, and elevated depth.

## 3. Keyboard Accessibility

Focusing the collapsed rail button opens the preview popover. Pressing Tab steps through headings inside the popover, and pressing Escape dismisses the preview and returns focus to the button cleanly.

## 4. Reduced Motion

Under \`prefers-reduced-motion: reduce\`, both the popover and the side-panel width transitions complete instantaneously with no slide or scale motion.

## 5. Verification Checklist

- Hover preview opens and swaps the outline icon to a pin icon.
- Moving across the bridge into the popover keeps it open past the leave delay.
- Clicking any heading scrolls smoothly and updates the active heading highlight.
- Clicking the pin button expands the docked panel with zero double-rendering.
- Collapsing again restores the resting 36 px rail cleanly.

## 6. Rollout Notes

Ship behind manual Mac verification before enabling merge. Keep all changes scoped to the desktop frontend with zero new dependencies.

${Array.from(
  { length: 12 },
  (_, index) =>
    `### 6.${index + 1} Follow-up Milestone ${index + 1}\n\nEach section adds realistic vertical scroll depth so clicking an entry in the floating outline popover visibly scrolls the plan preview and updates the active heading marker.\n`,
).join('\n')}
`;

const REOPEN = '.workspace-panel:not([hidden]) .document-outline-reopen';
const TOGGLE = '.workspace-panel:not([hidden]) .document-outline-toggle';
const SLOT = '.workspace-panel:not([hidden]) .document-outline-slot';
const DIVIDER = '.workspace-panel:not([hidden]) .document-outline-divider';
const POPOVER = '.document-outline-popover';
const BRIDGE = '.document-outline-bridge';
const OUTSIDE = '.title-bar';

describe('Plan outline hover preview popover', () => {
  it('supports hover preview, pin icon swap, pointer bridge, heading jump, Escape, and pinning in Clearwater light and dark', async () => {
    const threadId = randomUUID();
    await invoke('workflow', {
      threadId,
      operation: 'create',
      input: {
        title: 'Outline hover preview',
        cwd: process.env.RIVER_PILOT_TEST_WORKSPACE,
      },
    });
    await invoke('workflow', {
      threadId,
      operation: 'create_plan',
      input: {
        name: 'Outline Hover Preview',
        overview:
          'Hover the collapsed plan outline button for an animated preview popover, or click to pin the side panel open.',
        plan: PLAN_MARKDOWN,
      },
    });
    await browser.execute(() => {
      window.localStorage.setItem('river-pilot-pane-left', 'hidden');
      window.localStorage.setItem('river-pilot-pane-right', 'shown');
      window.localStorage.setItem('river-pilot-palette', 'clearwater');
      window.localStorage.setItem('river-pilot-theme', 'light');
    });
    await seedThreadOnReload(threadId);
    await browser.refresh();
    await browser.setWindowSize(1600, 900);
    await $('.workspace-panel:not([hidden]) .plan-preview h1').waitForDisplayed({
      timeout: 15_000,
    });
    await setPaneWidth(1160);
    await setClearwater('light');

    // Wide pane starts with the pinned outline open at 200 px.
    await browser.waitUntil(() =>
      browser.execute(() => {
        const shell = document.querySelector(
          '.workspace-panel:not([hidden]) .document-reader-shell',
        );
        const outline = shell?.querySelector('.document-outline');
        return (
          !!shell?.hasAttribute('data-wide') &&
          !!outline &&
          outline.getBoundingClientRect().width >= 195
        );
      }),
    );

    // Collapse the outline and wait for the 200 ms width transition to settle at 36 px.
    await $(TOGGLE).click();
    await settleAnimations();
    const collapsed = await browser.execute(
      (slotSel, reopenSel) => {
        const slot = document.querySelector(slotSel);
        const reopen = document.querySelector(reopenSel);
        return {
          openAttr: slot?.dataset.open,
          slotWidth: Math.round(slot?.getBoundingClientRect().width ?? 0),
          hasDockedOutline: !!document.querySelector(
            '.workspace-panel:not([hidden]) .document-outline',
          ),
          hasPopover: !!document.querySelector('.document-outline-popover'),
          icon: reopen?.querySelector('svg')?.dataset.outlineIcon,
          label: reopen?.getAttribute('aria-label'),
          title: reopen?.getAttribute('title'),
        };
      },
      SLOT,
      REOPEN,
    );
    assert.deepEqual(collapsed, {
      openAttr: 'false',
      slotWidth: 36,
      hasDockedOutline: false,
      hasPopover: false,
      icon: 'outline',
      label: 'Show outline',
      title: 'Show outline',
    });

    // Clear post-collapse focus ring before testing pointer hover in Clearwater Light.
    await browser.execute(() => document.activeElement?.blur());
    await movePointer(OUTSIDE, REOPEN);
    await $('.document-outline-popover[data-state="open"]').waitForExist();
    await settleAnimations();

    const lightState = await browser.execute((reopenSel) => {
      const reopen = document.querySelector(reopenSel);
      const popover = document.querySelector('.document-outline-popover');
      const bridge = document.querySelector('.document-outline-bridge');
      const btnRect = reopen.getBoundingClientRect();
      const popRect = popover.getBoundingClientRect();
      const bridgeRect = bridge.getBoundingClientRect();
      const gapMidX = btnRect.left + btnRect.width / 2;
      const gapMidY = (btnRect.bottom + popRect.top) / 2;
      const hitGap = document.elementFromPoint(gapMidX, gapMidY);
      const hitButton = document.elementFromPoint(
        btnRect.left + btnRect.width / 2,
        btnRect.top + btnRect.height / 2,
      );
      const hitPopover = document.elementFromPoint(
        popRect.left + popRect.width / 2,
        popRect.top + Math.min(48, popRect.height / 2),
      );
      return {
        icon: reopen.querySelector('svg')?.dataset.outlineIcon,
        label: reopen.getAttribute('aria-label'),
        title: reopen.getAttribute('title'),
        expanded: reopen.getAttribute('aria-expanded'),
        parentTag: popover.parentElement?.tagName,
        opacity: window.getComputedStyle(popover).opacity,
        entries: popover.querySelectorAll('.document-outline-list button').length,
        inViewport:
          popRect.left >= 8 &&
          popRect.top >= 8 &&
          popRect.right <= window.innerWidth - 8 &&
          popRect.bottom <= window.innerHeight - 8,
        belowButton: popRect.top > btnRect.bottom,
        bridgeConnects: bridgeRect.top <= btnRect.bottom && bridgeRect.bottom >= popRect.top,
        gapHitsBridge: hitGap === bridge,
        buttonClickable: reopen.contains(hitButton),
        hitInsidePopover: popover.contains(hitPopover),
      };
    }, REOPEN);
    assert.equal(lightState.icon, 'pin', JSON.stringify(lightState));
    assert.equal(lightState.label, 'Pin outline open', JSON.stringify(lightState));
    assert.equal(lightState.title, 'Pin outline open', JSON.stringify(lightState));
    assert.equal(lightState.expanded, 'true', JSON.stringify(lightState));
    assert.equal(lightState.parentTag, 'BODY', JSON.stringify(lightState));
    assert.equal(lightState.opacity, '1', JSON.stringify(lightState));
    assert.ok(lightState.entries >= 10, JSON.stringify(lightState));
    assert.equal(lightState.inViewport, true, JSON.stringify(lightState));
    assert.equal(lightState.belowButton, true, JSON.stringify(lightState));
    assert.equal(lightState.bridgeConnects, true, JSON.stringify(lightState));
    assert.equal(lightState.gapHitsBridge, true, JSON.stringify(lightState));
    assert.equal(lightState.buttonClickable, true, JSON.stringify(lightState));
    assert.equal(lightState.hitInsidePopover, true, JSON.stringify(lightState));

    await saveShot('outline-hover-clearwater-light');

    // Switch to Clearwater Dark, leave & re-hover, verify & capture screenshot.
    await movePointer(REOPEN, OUTSIDE);
    await $(POPOVER).waitForExist({ reverse: true });
    await setClearwater('dark');
    await movePointer(OUTSIDE, REOPEN);
    await $('.document-outline-popover[data-state="open"]').waitForExist();
    await settleAnimations();

    const darkIcon = await browser.execute(
      (reopenSel) => document.querySelector(`${reopenSel} svg`)?.getAttribute('data-outline-icon'),
      REOPEN,
    );
    assert.equal(darkIcon, 'pin');
    await saveShot('outline-hover-clearwater-dark');

    // Cross the pointer bridge from button -> bridge -> popover and stay past the 100 ms leave delay.
    await movePointer(REOPEN, BRIDGE);
    await movePointer(BRIDGE, POPOVER);
    await browser.pause(180);
    assert.equal(
      await browser.execute(
        () => document.querySelector('.document-outline-popover')?.dataset.state,
      ),
      'open',
      'Popover must stay open after crossing pointer bridge into popover',
    );

    // Clicking an entry inside the popover with the mouse jumps to that heading,
    // updates the active highlight, and does not leave sticky focus blocking mouse-leave close.
    await browser.execute(() => {
      const btn = document.querySelector(
        '.document-outline-popover button[title*="Verification Checklist"]',
      );
      if (!btn) throw new Error('Missing Verification Checklist outline button');
      const rect = btn.getBoundingClientRect();
      const coords = {
        bubbles: true,
        cancelable: true,
        button: 0,
        clientX: rect.left + rect.width / 2,
        clientY: rect.top + rect.height / 2,
      };
      btn.dispatchEvent(new PointerEvent('pointerdown', coords));
      const downNotCancelled = btn.dispatchEvent(new MouseEvent('mousedown', coords));
      if (downNotCancelled) btn.focus();
      btn.dispatchEvent(new PointerEvent('pointerup', coords));
      btn.dispatchEvent(new MouseEvent('mouseup', coords));
      btn.dispatchEvent(new MouseEvent('click', { ...coords, detail: 1 }));
    });
    await browser.waitUntil(
      () =>
        browser.execute(() => {
          const preview = document.querySelector('.workspace-panel:not([hidden]) .plan-preview');
          const active = document.querySelector(
            '.document-outline-popover .document-outline-list button.active',
          );
          return (
            (preview?.scrollTop ?? 0) > 100 &&
            active?.textContent?.includes('Verification Checklist')
          );
        }),
      {
        timeoutMsg: 'Clicking popover outline entry did not scroll plan and update active heading',
      },
    );

    // Leaving both button and popover closes the popover cleanly after the delay + exit animation.
    await movePointer(POPOVER, OUTSIDE);
    await $(POPOVER).waitForExist({ reverse: true });
    const afterLeaveIcon = await browser.execute(
      (reopenSel) => document.querySelector(`${reopenSel} svg`)?.getAttribute('data-outline-icon'),
      REOPEN,
    );
    assert.equal(afterLeaveIcon, 'outline');

    // Keyboard focus on the collapsed button opens the preview; Tab enters it, Shift+Tab
    // returns to the button, Escape closes cleanly, and Tab from the final entry enters the plan.
    await browser.execute((reopenSel) => {
      document.activeElement?.blur();
      document.querySelector(reopenSel).focus();
    }, REOPEN);
    await $('.document-outline-popover[data-state="open"]').waitForExist();
    await settleAnimations();
    await browser.execute((reopenSel) => {
      document
        .querySelector(reopenSel)
        .dispatchEvent(
          new window.KeyboardEvent('keydown', { key: 'Tab', bubbles: true, cancelable: true }),
        );
    }, REOPEN);
    const focusedInsidePopover = await browser.execute(() =>
      document.querySelector('.document-outline-popover')?.contains(document.activeElement),
    );
    assert.equal(
      focusedInsidePopover,
      true,
      'Tab should move focus into the outline preview popover',
    );

    // Shift+Tab on the first entry returns focus to the trigger button while keeping preview open.
    await browser.execute(() => {
      document.activeElement?.dispatchEvent(
        new window.KeyboardEvent('keydown', {
          key: 'Tab',
          shiftKey: true,
          bubbles: true,
          cancelable: true,
        }),
      );
    });
    const returnedToReopen = await browser.execute(
      (reopenSel) =>
        document.activeElement === document.querySelector(reopenSel) &&
        document.querySelector('.document-outline-popover')?.dataset.state === 'open',
      REOPEN,
    );
    assert.equal(
      returnedToReopen,
      true,
      'Shift+Tab on first entry should return focus to the button',
    );

    // Tab back in, then Escape closes cleanly and restores focus to the button without reopening.
    await browser.execute((reopenSel) => {
      document
        .querySelector(reopenSel)
        .dispatchEvent(
          new window.KeyboardEvent('keydown', { key: 'Tab', bubbles: true, cancelable: true }),
        );
    }, REOPEN);
    await browser.execute(() =>
      window.dispatchEvent(
        new window.KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }),
      ),
    );
    await $(POPOVER).waitForExist({ reverse: true });
    const afterEscape = await browser.execute((reopenSel) => {
      const reopen = document.querySelector(reopenSel);
      return {
        focusedReopen: document.activeElement === reopen,
        icon: reopen?.querySelector('svg')?.dataset.outlineIcon,
        hasDockedOutline: !!document.querySelector(
          '.workspace-panel:not([hidden]) .document-outline',
        ),
      };
    }, REOPEN);
    assert.deepEqual(afterEscape, {
      focusedReopen: true,
      icon: 'outline',
      hasDockedOutline: false,
    });

    // Tabbing past the final entry in the popover closes it and advances focus to the plan scroller.
    await browser.execute((reopenSel) => {
      document.activeElement?.blur();
      document.querySelector(reopenSel).focus();
    }, REOPEN);
    await $('.document-outline-popover[data-state="open"]').waitForExist();
    await browser.execute(() => {
      const entries = document.querySelectorAll(
        '.document-outline-popover .document-outline-list button',
      );
      const last = entries[entries.length - 1];
      last.focus();
      last.dispatchEvent(
        new window.KeyboardEvent('keydown', { key: 'Tab', bubbles: true, cancelable: true }),
      );
    });
    await $(POPOVER).waitForExist({ reverse: true });
    const focusedPlanScroller = await browser.execute(
      () =>
        document.activeElement ===
        document.querySelector('.workspace-panel:not([hidden]) .plan-preview'),
    );
    assert.equal(
      focusedPlanScroller,
      true,
      'Tabbing past the final popover entry should focus the plan preview scroller',
    );

    // Resizing the pane while the preview is open keeps the popover aligned with the moved anchor.
    await browser.execute((reopenSel) => {
      document.activeElement?.blur();
      document.querySelector(reopenSel).focus();
    }, REOPEN);
    await $('.document-outline-popover[data-state="open"]').waitForExist();
    await setPaneWidth(1060);
    await browser.waitUntil(() =>
      browser.execute((reopenSel) => {
        const btn = document.querySelector(reopenSel)?.getBoundingClientRect();
        const pop = document.querySelector('.document-outline-popover')?.getBoundingClientRect();
        return !!btn && !!pop && Math.abs(pop.left - btn.left) <= 1;
      }, REOPEN),
    );
    await browser.execute(() => document.activeElement?.blur());
    await $(POPOVER).waitForExist({ reverse: true });
    await setPaneWidth(1160);

    // Hover and click the pin button to expand the side panel cleanly with zero double-rendering.
    await browser.execute(() => document.activeElement?.blur());
    await movePointer(OUTSIDE, REOPEN);
    await $('.document-outline-popover[data-state="open"]').waitForExist();
    await $(REOPEN).click();
    const immediatePin = await browser.execute(
      (slotSel) => ({
        hasPopover: !!document.querySelector('.document-outline-popover'),
        hasDockedOutline: !!document.querySelector(
          '.workspace-panel:not([hidden]) .document-outline',
        ),
        openAttr: document.querySelector(slotSel)?.dataset.open,
      }),
      SLOT,
    );
    assert.deepEqual(immediatePin, {
      hasPopover: false,
      hasDockedOutline: true,
      openAttr: 'true',
    });
    await settleAnimations();
    const pinnedWidth = await browser.execute(
      (slotSel) => Math.round(document.querySelector(slotSel).getBoundingClientRect().width),
      SLOT,
    );
    assert.equal(pinnedWidth, 200);

    // Collapsing again returns cleanly to the 36 px rail.
    await $(TOGGLE).click();
    await settleAnimations();
    const recollapsed = await browser.execute(
      (slotSel) => ({
        slotWidth: Math.round(document.querySelector(slotSel).getBoundingClientRect().width),
        hasDockedOutline: !!document.querySelector(
          '.workspace-panel:not([hidden]) .document-outline',
        ),
        hasPopover: !!document.querySelector('.document-outline-popover'),
      }),
      SLOT,
    );
    assert.deepEqual(recollapsed, {
      slotWidth: 36,
      hasDockedOutline: false,
      hasPopover: false,
    });
  });

  it('resizes the expanded outline by dragging the divider, clamps bounds, persists across reload, and resets on double-click', async () => {
    const threadId = randomUUID();
    await invoke('workflow', {
      threadId,
      operation: 'create',
      input: {
        title: 'Outline divider resize',
        cwd: process.env.RIVER_PILOT_TEST_WORKSPACE,
      },
    });
    await invoke('workflow', {
      threadId,
      operation: 'create_plan',
      input: {
        name: 'Outline Divider Resize',
        overview: 'Drag the divider between the expanded outline and plan body to resize it.',
        plan: PLAN_MARKDOWN,
      },
    });
    await browser.execute(() => {
      window.localStorage.setItem('river-pilot-pane-left', 'hidden');
      window.localStorage.setItem('river-pilot-pane-right', 'shown');
      window.localStorage.setItem('river-pilot-palette', 'clearwater');
      window.localStorage.setItem('river-pilot-theme', 'light');
      window.localStorage.setItem('river-pilot-document-outline', 'shown');
      window.localStorage.removeItem('river-pilot-document-outline-width');
    });
    await seedThreadOnReload(threadId);
    await browser.refresh();
    await browser.setWindowSize(1600, 900);
    await $('.workspace-panel:not([hidden]) .plan-preview h1').waitForDisplayed({
      timeout: 15_000,
    });
    await setPaneWidth(1160);
    await setClearwater('light');
    await $(DIVIDER).waitForDisplayed();

    const dragDivider = (deltaX) =>
      browser.executeAsync(
        (dividerSel, slotSel, dx, done) => {
          const handle = document.querySelector(dividerSel);
          const slot = document.querySelector(slotSel);
          const start = handle.getBoundingClientRect().left;
          const end = start + dx;
          const event = (type, clientX) =>
            new PointerEvent(type, {
              pointerId: 1,
              isPrimary: true,
              button: 0,
              clientX,
              bubbles: true,
            });
          handle.dispatchEvent(event('pointerdown', start));
          window.dispatchEvent(event('pointermove', end));
          // Flush a layout/paint frame while `data-outline-resizing` keeps transitions disabled,
          // verifying immediate drag responsiveness before releasing the pointer.
          window.requestAnimationFrame(() => {
            const liveWidth = Math.round(slot.getBoundingClientRect().width);
            const dragging = handle.hasAttribute('data-dragging');
            const hasShield = !!document.querySelector('.resize-shield');
            window.dispatchEvent(event('pointerup', end));
            done({ liveWidth, dragging, hasShield });
          });
        },
        DIVIDER,
        SLOT,
        deltaX,
      );

    const measureOutline = () =>
      browser.execute(
        (slotSel, dividerSel) => {
          const slot = document.querySelector(slotSel);
          const nav = slot?.querySelector('.document-outline');
          const body = document.querySelector('.workspace-panel:not([hidden]) .plan-preview');
          const divider = document.querySelector(dividerSel);
          return {
            slotWidth: Math.round(slot?.getBoundingClientRect().width ?? 0),
            navWidth: Math.round(nav?.getBoundingClientRect().width ?? 0),
            bodyWidth: Math.round(body?.getBoundingClientRect().width ?? 0),
            cursor: divider ? window.getComputedStyle(divider).cursor : '',
            saved: window.localStorage.getItem('river-pilot-document-outline-width'),
          };
        },
        SLOT,
        DIVIDER,
      );

    const initial = await measureOutline();
    assert.equal(initial.slotWidth, 200);
    assert.equal(initial.navWidth, 200);
    assert.equal(initial.cursor, 'col-resize');

    // Dragging wider updates immediately (before pointerup, with transitions suppressed) and persists.
    const liveDrag = await dragDivider(120);
    assert.equal(liveDrag.dragging, true, JSON.stringify(liveDrag));
    assert.equal(liveDrag.hasShield, true, JSON.stringify(liveDrag));
    assert.ok(
      Math.abs(liveDrag.liveWidth - 320) <= 2,
      `Expected ~320 px immediately during drag: ${JSON.stringify(liveDrag)}`,
    );
    const widened = await measureOutline();
    assert.ok(
      Math.abs(widened.slotWidth - 320) <= 2,
      `Expected ~320 px after +120 drag: ${JSON.stringify(widened)}`,
    );
    assert.equal(widened.navWidth, widened.slotWidth);
    assert.equal(widened.saved, String(widened.slotWidth));

    // Verify Clearwater hover/dragging highlight matches --control in light and dark modes.
    for (const mode of ['light', 'dark']) {
      await setClearwater(mode);
      const matchesControl = await browser.execute((dividerSel) => {
        const divider = document.querySelector(dividerSel);
        const start = divider.getBoundingClientRect().left;
        divider.dispatchEvent(
          new PointerEvent('pointerdown', {
            pointerId: 1,
            isPrimary: true,
            button: 0,
            clientX: start,
            bubbles: true,
          }),
        );
        const probe = document.createElement('div');
        probe.style.backgroundColor = 'var(--control)';
        document.body.append(probe);
        const expected = window.getComputedStyle(probe).backgroundColor;
        probe.remove();
        // Cancel transitions so we read the exact target drag color immediately.
        divider.style.transition = 'none';
        const actual = window.getComputedStyle(divider).backgroundColor;
        const dragging = divider.hasAttribute('data-dragging');
        divider.style.transition = '';
        window.dispatchEvent(
          new PointerEvent('pointerup', {
            pointerId: 1,
            isPrimary: true,
            button: 0,
            clientX: start,
            bubbles: true,
          }),
        );
        return { dragging, actual, expected };
      }, DIVIDER);
      assert.equal(matchesControl.dragging, true, `${mode}: ${JSON.stringify(matchesControl)}`);
      assert.equal(
        matchesControl.actual,
        matchesControl.expected,
        `${mode}: ${JSON.stringify(matchesControl)}`,
      );
    }

    // Clamp to minimum (140 px) and maximum (480 px), plus dynamic content-min clamping at 1040 px.
    await dragDivider(-300);
    const narrowed = await measureOutline();
    assert.equal(narrowed.slotWidth, 140);
    assert.equal(narrowed.saved, '140');

    await dragDivider(600);
    const maxed = await measureOutline();
    assert.equal(maxed.slotWidth, 480);
    assert.equal(maxed.saved, '480');

    await setPaneWidth(1040);
    await settleAnimations();
    const clampedNarrow = await measureOutline();
    assert.ok(
      clampedNarrow.slotWidth <= 400 && clampedNarrow.bodyWidth >= 638,
      `Expected dynamic content-min clamping at 1040 px pane: ${JSON.stringify(clampedNarrow)}`,
    );
    assert.equal(clampedNarrow.saved, '480');

    await setPaneWidth(1160);
    await settleAnimations();
    const restoredWide = await measureOutline();
    assert.equal(restoredWide.slotWidth, 480);

    // Custom width persists across reload and collapse/reopen.
    await dragDivider(-160);
    const custom = await measureOutline();
    assert.ok(Math.abs(custom.slotWidth - 320) <= 2, JSON.stringify(custom));

    await browser.refresh();
    await $('.workspace-panel:not([hidden]) .plan-preview h1').waitForDisplayed({
      timeout: 15_000,
    });
    await setPaneWidth(1160);
    await $(DIVIDER).waitForDisplayed();
    await settleAnimations();
    const afterReload = await measureOutline();
    assert.equal(afterReload.slotWidth, custom.slotWidth);

    await $(TOGGLE).click();
    await settleAnimations();
    assert.equal(await $(DIVIDER).isExisting(), false);
    await $(REOPEN).click();
    await settleAnimations();
    const afterReopen = await measureOutline();
    assert.equal(afterReopen.slotWidth, custom.slotWidth);

    // Double-click resets width to the 200 px default.
    await browser.execute((dividerSel) => {
      document
        .querySelector(dividerSel)
        .dispatchEvent(new MouseEvent('dblclick', { bubbles: true }));
    }, DIVIDER);
    await settleAnimations();
    const afterReset = await measureOutline();
    assert.equal(afterReset.slotWidth, 200);
    assert.equal(afterReset.saved, '200');
  });
});
