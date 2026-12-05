import { browser, $ } from '@wdio/globals';

export async function tabAction(label) {
  await $('.editor-tab.active').waitForExist();
  await browser.execute(() => {
    const tab = document.querySelector('.editor-tab.active');
    const rect = tab.getBoundingClientRect();
    tab.dispatchEvent(
      new window.MouseEvent('contextmenu', {
        bubbles: true,
        cancelable: true,
        clientX: rect.left + 10,
        clientY: rect.bottom,
      }),
    );
  });
  await $('.editor-tab-menu').$(`button=${label}`).click();
}

export async function renameEditor(name) {
  await tabAction('Rename…');
  await $('[aria-label="Name"]').setValue(name);
  await $('[aria-label="Rename document"]').$('button=Rename').click();
  await $('[aria-label="Rename document"]').waitForExist({ reverse: true });
}

export async function saveEditor() {
  await $('.editor-tab.active .close-tab.dirty').waitForExist();
  await editorKey('s');
  await $('.editor-tab.active .close-tab.dirty').waitForExist({ reverse: true });
}

export async function editorKey(key) {
  await browser.execute((key) => {
    const panel = document.querySelector('.workspace-panel:not([hidden])');
    const target = panel.querySelector('.cm-content') ?? panel;
    target.focus();
    const mac = window.navigator.platform.toLowerCase().includes('mac');
    target.dispatchEvent(
      new window.KeyboardEvent('keydown', {
        key,
        metaKey: mac,
        ctrlKey: !mac,
        bubbles: true,
        cancelable: true,
      }),
    );
  }, key);
}
