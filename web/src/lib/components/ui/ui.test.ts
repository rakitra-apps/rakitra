import { cleanup, fireEvent, render, screen } from '@testing-library/svelte';
import { afterEach, beforeAll, describe, expect, it, vi } from 'vitest';
import { t } from '../../i18n/index.ts';
import { stubDialog, text } from '../testing.ts';
import Alert from './Alert.svelte';
import Button from './Button.svelte';
import Card from './Card.svelte';
import ConfirmDialog from './ConfirmDialog.svelte';
import CopyText from './CopyText.svelte';
import Dialog from './Dialog.svelte';
import EmptyState from './EmptyState.svelte';
import Field from './Field.svelte';
import LogViewer from './LogViewer.svelte';
import Select from './Select.svelte';
import StatusBadge from './StatusBadge.svelte';
import TextArea from './TextArea.svelte';

beforeAll(stubDialog);
afterEach(cleanup);

describe('simple components', () => {
  it('shows an alert only when there is a message', async () => {
    const view = render(Alert, { message: null });
    expect(screen.queryByRole('alert')).toBeNull();
    await view.rerender({ message: 'broken' });
    expect(screen.getByRole('alert').textContent).toContain('broken');
    await view.rerender({ message: 'saved', kind: 'info' });
    expect(screen.getByRole('status').textContent).toContain('saved');
  });

  it('draws a button that does not submit unless told to', () => {
    render(Button, { children: text('plain') });
    expect(screen.getByRole('button').getAttribute('type')).toBe('button');
    cleanup();
    render(Button, { children: text('send'), type: 'submit', variant: 'default', class: 'x' });
    expect(screen.getByRole('button').className).toContain('x');
  });

  it('names a card and an empty state', () => {
    render(Card, { title: 'Servers', children: text('body') });
    expect(screen.getByRole('region', { name: 'Servers' })).toBeTruthy();
    render(EmptyState, { message: 'nothing yet' });
    expect(screen.getByText('nothing yet')).toBeTruthy();
  });

  it('always writes the status as words beside its colour', () => {
    render(StatusBadge, { status: 'online' });
    expect(screen.getByText(t('status.online'), { exact: false })).toBeTruthy();
    render(StatusBadge, { status: 'offline', label: 'Stopped' });
    expect(screen.getByText('Stopped', { exact: false })).toBeTruthy();
  });

  it('labels its form controls', async () => {
    render(Field, { label: 'Name', value: 'a' });
    expect((screen.getByLabelText('Name') as HTMLInputElement).value).toBe('a');
    render(TextArea, { label: 'Lines', value: 'b' });
    expect((screen.getByLabelText('Lines') as HTMLTextAreaElement).value).toBe('b');
    cleanup();
    render(Field, { label: 'Empty' });
    render(TextArea, { label: 'Blank' });
    const onchange = vi.fn();
    render(Select, {
      label: 'Server',
      value: '',
      options: [
        { value: '', label: 'All' },
        { value: 's1', label: 'main' },
      ],
      onchange,
    });
    await fireEvent.change(screen.getByLabelText('Server'), { target: { value: 's1' } });
    expect(onchange).toHaveBeenCalledWith('s1');
  });
});

describe('CopyText', () => {
  it('says copied only when there is a clipboard', async () => {
    render(CopyText, { text: 'secret', label: 'Token' });
    await fireEvent.click(screen.getByRole('button'));
    expect(screen.getByRole('button').textContent).toContain(t('common.copy'));
    const writeText = vi.fn().mockResolvedValue(undefined);
    vi.stubGlobal('navigator', { clipboard: { writeText } });
    await fireEvent.click(screen.getByRole('button'));
    expect(writeText).toHaveBeenCalledWith('secret');
    await vi.waitFor(() =>
      expect(screen.getByRole('button').textContent).toContain(t('common.copied')),
    );
    vi.unstubAllGlobals();
  });
});

describe('dialogs', () => {
  it('opens and closes with the property and tells when the user closes it', async () => {
    const onclose = vi.fn();
    const view = render(Dialog, { open: false, title: 'Title', onclose, children: text('body') });
    const dialog = view.container.querySelector('dialog') as HTMLDialogElement;
    expect(dialog.open).toBe(false);
    await view.rerender({ open: true, title: 'Title', onclose, children: text('body') });
    expect(dialog.open).toBe(true);
    dialog.close();
    expect(onclose).toHaveBeenCalledTimes(1);
    await view.rerender({ open: false, title: 'Title', onclose, children: text('body') });
    expect(dialog.open).toBe(false);
  });

  it('confirms only once the name is typed', async () => {
    const onconfirm = vi.fn();
    const onclose = vi.fn();
    const view = render(ConfirmDialog, {
      open: true,
      title: 'Delete',
      description: 'Gone for good',
      action: 'Delete app',
      name: 'web',
      onconfirm,
      onclose,
    });
    const submit = screen.getByRole('button', { name: 'Delete app' }) as HTMLButtonElement;
    expect(submit.disabled).toBe(true);
    await fireEvent.submit(view.container.querySelector('form') as HTMLFormElement);
    expect(onconfirm).not.toHaveBeenCalled();
    await fireEvent.input(screen.getByRole('textbox'), { target: { value: 'web' } });
    expect(submit.disabled).toBe(false);
    await fireEvent.submit(view.container.querySelector('form') as HTMLFormElement);
    expect(onconfirm).toHaveBeenCalledTimes(1);
    await fireEvent.click(screen.getByRole('button', { name: t('common.cancel') }));
    expect(onclose).toHaveBeenCalled();
  });

  it('needs no typing without a name', async () => {
    const onconfirm = vi.fn();
    const view = render(ConfirmDialog, {
      open: true,
      title: 'Restart',
      description: 'Now',
      action: 'Restart',
      onconfirm,
      onclose: () => {},
    });
    await fireEvent.submit(view.container.querySelector('form') as HTMLFormElement);
    expect(onconfirm).toHaveBeenCalled();
  });
});

describe('LogViewer', () => {
  it('follows the end until the reader scrolls up', async () => {
    const view = render(LogViewer, { lines: [], label: 'Log' });
    expect(screen.getByText(t('logs.empty'))).toBeTruthy();
    await view.rerender({ lines: ['<b>one</b>'], label: 'Log' });
    const box = screen.getByRole('log');
    expect(box.textContent).toContain('<b>one</b>');
    const toggle = screen.getByRole('button');
    expect(toggle.getAttribute('aria-pressed')).toBe('true');
    await fireEvent.scroll(box);
    expect(toggle.getAttribute('aria-pressed')).toBe('true');
    Object.defineProperty(box, 'scrollHeight', { value: 500, configurable: true });
    await fireEvent.scroll(box);
    expect(toggle.getAttribute('aria-pressed')).toBe('false');
    await view.rerender({ lines: ['one', 'two'], label: 'Log' });
    await fireEvent.click(toggle);
    expect(toggle.getAttribute('aria-pressed')).toBe('true');
  });
});
