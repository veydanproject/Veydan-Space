// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// «Save as» of the messenger's viewer, for a channel's post: written by the
// channels' own command, the messenger knows nothing of the post.

import { describe, expect, it } from 'vitest';
import channelMediaSource from './ChannelMedia.svelte?raw';
import channelsApiSource from './api.ts?raw';

describe('a channel\'s post in the viewer', () => {
  it('is saved by the channels\' command, with the ids of its channel and of its post', () => {
    expect(channelsApiSource).toMatch(/mediaSaveAs: \(communityId: string, messageId: string, dest: string\) => call<void>\('channel_media_save_as', \{ communityId, messageId, dest \}\)/);
    expect(channelMediaSource).toMatch(/return \(dest: string\) => channelsApi\.mediaSaveAs\(it\.community_id, it\.id, dest\);/);
  });

  it('gives its saver for a picture and for a video', () => {
    expect(channelMediaSource).toMatch(/viewer\.open\(\{ messageId: item\.id, kind: 'image', src, name: m\.name, size: m\.size, save: saver\(item\), toGallery: gallery\(item\) \}\)/);
    expect(channelMediaSource).toMatch(/viewer\.open\(\{ messageId: item\.id, kind: 'video', src: playSrc, name: m\.name, size: m\.size, save: saver\(item\), toGallery: gallery\(item\) \}\)/);
    expect(channelMediaSource.match(/viewer\.open\(/g)).toHaveLength(2);
  });

  it('is put into the gallery by the channels\' command too', () => {
    expect(channelsApiSource).toMatch(/mediaToGallery: \(communityId: string, messageId: string, name: string\) => call<void>\('channel_media_save_gallery', \{ communityId, messageId, name \}\)/);
    expect(channelMediaSource).toMatch(/channelsApi\.mediaToGallery\(it\.community_id, it\.id, name\)/);
  });
});
