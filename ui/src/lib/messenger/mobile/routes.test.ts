// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

import { describe, expect, it } from 'vitest';
import { BASE, callHref, callsHref, chatHref, contactsHref, groupsHref, onConversation, openHref, sectionItemHref, shouldFollow } from './routes';

const at = (url: string) => {
  const u = new URL(url, 'http://app');
  return { pathname: u.pathname, search: u.search };
};

const A = `dm:${'a'.repeat(64)}`;
const B = `group:${'b'.repeat(64)}`;

describe('chatHref', () => {
  it('carries the search the chat opens filtered by', () => {
    expect(chatHref(A)).toBe(`${BASE}/chat?id=${encodeURIComponent(A)}`);
    const u = new URL(chatHref(A, 'ёлка & co'), 'http://app');
    expect([u.searchParams.get('id'), u.searchParams.get('q')]).toEqual([A, 'ёлка & co']);
  });
});

describe('openHref', () => {
  it('sends a row of a module section to its own screen, any other chat to the chat', () => {
    const C = `channel:${'c'.repeat(64)}`;
    expect(openHref(C, true)).toBe(sectionItemHref(C));
    expect(openHref(A, false)).toBe(chatHref(A));
  });
});

describe('shouldFollow', () => {
  it('does not go again to the chat on the screen', () => {
    expect(shouldFollow(chatHref(A), at(chatHref(A)))).toBe(false);
    // The same chat with its id written out.
    expect(shouldFollow(chatHref(A), at(`${BASE}/chat?id=${A}`))).toBe(false);
    expect(shouldFollow(BASE, at(BASE))).toBe(false);
  });

  it('goes to another chat, to the list, from a call', () => {
    expect(shouldFollow(chatHref(B), at(chatHref(A)))).toBe(true);
    expect(shouldFollow(BASE, at(chatHref(A)))).toBe(true);
    expect(shouldFollow(chatHref(A), at(BASE))).toBe(true);
    expect(shouldFollow(chatHref(A), at(callHref()))).toBe(true);
  });
});

describe('the tabs of the bar', () => {
  it('are the list, the groups and the calls', () => {
    expect([BASE, groupsHref(), callsHref(), contactsHref()]).toEqual(['/messenger', '/messenger/groups', '/messenger/calls', '/messenger/contacts']);
    expect(shouldFollow(chatHref(A), at(callsHref()))).toBe(true);
  });
});

describe('onConversation', () => {
  it('is a chat or a row of a section, nothing else', () => {
    const path = (href: string) => new URL(href, 'http://app').pathname;
    expect(onConversation(path(chatHref('dm:a')))).toBe(true);
    expect(onConversation(path(sectionItemHref('channel:a')))).toBe(true);
    for (const href of [BASE, groupsHref(), callsHref(), contactsHref(), callHref()]) expect(onConversation(path(href))).toBe(false);
  });
});
