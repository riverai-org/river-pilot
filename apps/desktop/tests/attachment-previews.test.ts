import { describe, expect, it } from 'vitest';
import { dropPreview, keepPreview, localPreview } from '../src/attachmentPreviews';

describe('attachment previews', () => {
  it('finds a Windows picture by the path the host saved it at and by its link', () => {
    // A message links a Windows path with `/` for `\`; the host names it with `\`.
    const saved = 'C:\\Users\\v\\AppData\\River Pilot\\attachments\\a.png';
    const linked = 'C:/Users/v/AppData/River Pilot/attachments/a.png';
    keepPreview(saved, 'data:image/png;base64,AQID');
    expect(localPreview(saved)).toBe('data:image/png;base64,AQID');
    expect(localPreview(linked)).toBe('data:image/png;base64,AQID');
    dropPreview(linked);
    expect(localPreview(saved)).toBeUndefined();
  });

  it('keeps any other path as it is', () => {
    keepPreview('/home/u/a\\b.png', 'data:image/png;base64,AQ');
    expect(localPreview('/home/u/a\\b.png')).toBe('data:image/png;base64,AQ');
    expect(localPreview('/home/u/a/b.png')).toBeUndefined();
    dropPreview('/home/u/a\\b.png');
  });
});
