import { describe, expect, it } from 'vitest';

import { countReadBodyLines, parseRevisionMismatch, splitFileIoMeta } from './fileIoMeta';

/** Wrap a compact JSON payload in the engine's three-line footer shape. */
function footer(marker: string, payload: string): string {
  return `${marker}\n${payload}\n<<<end>>>\n`;
}

const READ_META_JSON =
  '{"items":[{"path":"/tmp/a.ts","revision":"ab12cd34ef56","from_line":1,"to_line":2,"total_lines":10,"complete":false,"next_from_line":3}],"batch_complete":false,"pending_from_index":null}';

describe('splitFileIoMeta', () => {
  it('should split the read body from the meta footer when a complete read_meta block ends the output', () => {
    const split = splitFileIoMeta(`1\tconst a = 1;\n2\tconst b = 2;\n${footer('<<<read_meta>>>', READ_META_JSON)}`);

    expect(split.body).toBe('1\tconst a = 1;\n2\tconst b = 2;');
    expect(split.readMeta).toEqual({
      items: [
        {
          path: '/tmp/a.ts',
          revision: 'ab12cd34ef56',
          fromLine: 1,
          toLine: 2,
          totalLines: 10,
          complete: false,
          nextFromLine: 3,
        },
      ],
      batchComplete: false,
      pendingFromIndex: null,
    });
    expect(split.editMeta).toBeNull();
    expect(split.writeMeta).toBeNull();
  });

  it('should map the batch fields when their values differ from the missing-field defaults', () => {
    // `complete: false` / `batchComplete: false` / `pendingFromIndex: null` are
    // exactly what a dropped field coerces to, so the sample above cannot tell a
    // real mapping from an absent one. These values can only come from the
    // snake_case footer keys.
    const payload =
      '{"items":[{"path":"/tmp/c.ts","revision":"ff00aa11","from_line":5,"to_line":9,"total_lines":9,"complete":true,"next_from_line":null}],"batch_complete":true,"pending_from_index":2}';
    const split = splitFileIoMeta(`5\tconst c = 3;\n${footer('<<<read_meta>>>', payload)}`);

    expect(split.readMeta).toEqual({
      items: [
        {
          path: '/tmp/c.ts',
          revision: 'ff00aa11',
          fromLine: 5,
          toLine: 9,
          totalLines: 9,
          complete: true,
          nextFromLine: null,
        },
      ],
      batchComplete: true,
      pendingFromIndex: 2,
    });
  });

  it('should keep the text as body when the marker appears inside file content without a closing block', () => {
    const text = ['--- /tmp/doc.md ---', '7\t<<<read_meta>>>', '8\tstill file content', ''].join('\n');
    const split = splitFileIoMeta(text);

    expect(split.body).toBe(text);
    expect(split.readMeta).toBeNull();
    expect(split.editMeta).toBeNull();
    expect(split.writeMeta).toBeNull();
  });

  it('should split only the trailing block when the body itself contains a complete-looking footer', () => {
    const text = `1\texample\n<<<read_meta>>>\n{"items":[]}\n<<<end>>>\n2\tmore content\n${footer(
      '<<<read_meta>>>',
      READ_META_JSON,
    )}`;
    const split = splitFileIoMeta(text);

    expect(split.body).toBe('1\texample\n<<<read_meta>>>\n{"items":[]}\n<<<end>>>\n2\tmore content');
    expect(split.readMeta?.items[0]?.path).toBe('/tmp/a.ts');
  });

  it('should keep the text as body when the meta JSON is malformed', () => {
    const text = `1\tconst a = 1;\n${footer('<<<edit_meta>>>', '{"path": "/tmp/a.ts",')}`;
    const split = splitFileIoMeta(text);

    expect(split.body).toBe(text);
    expect(split.readMeta).toBeNull();
    expect(split.editMeta).toBeNull();
    expect(split.writeMeta).toBeNull();
  });

  it('should keep the text as body when the meta JSON is not an object', () => {
    const text = `1\tconst a = 1;\n${footer('<<<write_meta>>>', '[1,2,3]')}`;
    const split = splitFileIoMeta(text);

    expect(split.body).toBe(text);
    expect(split.writeMeta).toBeNull();
  });

  it('should keep the text as body when the line before the JSON is an inherited object key', () => {
    // A plain-object marker table would resolve `toString` from the prototype
    // and split on a block that is not a footer at all.
    const text = `1\ttoString\n${footer('toString', READ_META_JSON)}`;
    const split = splitFileIoMeta(text);

    expect(split.body).toBe(text);
    expect(split.readMeta).toBeNull();
    expect(split.editMeta).toBeNull();
    expect(split.writeMeta).toBeNull();
  });

  it('should keep the text as body when the start marker line carries leading whitespace', () => {
    // The start marker must own its whole line: an indented marker is body text
    // (e.g. a file that quotes the footer shape itself).
    const text = `1\tconst a = 1;\n${footer(' <<<read_meta>>>', READ_META_JSON)}`;
    const split = splitFileIoMeta(text);

    expect(split.body).toBe(text);
    expect(split.readMeta).toBeNull();
    expect(split.editMeta).toBeNull();
    expect(split.writeMeta).toBeNull();
  });

  it('should keep the text as body when the end marker is not the last line', () => {
    // The anchor rule: the end marker closes the block. A block followed by
    // another line is not a footer, and must never swallow that line.
    const text = `1\tconst a = 1;\n${footer('<<<read_meta>>>', READ_META_JSON)}trailing line\n`;
    const split = splitFileIoMeta(text);

    expect(split.body).toBe(text);
    expect(split.readMeta).toBeNull();
  });

  it('should keep the text as body when a blank line follows the end marker', () => {
    // The end marker must be the last line. Exactly one trailing newline is the
    // engine's own terminator; anything beyond it means the block is not final.
    const text = `1\tconst a = 1;\n${footer('<<<read_meta>>>', READ_META_JSON)}\n`;
    const split = splitFileIoMeta(text);

    expect(split.body).toBe(text);
    expect(split.readMeta).toBeNull();
  });

  it('should split edit and write meta footers the same way', () => {
    const edited = splitFileIoMeta(
      `Edited /tmp/a.ts\n${footer('<<<edit_meta>>>', '{"path":"/tmp/a.ts","revision":"ab12cd34ef56","hunks_applied":2}')}`,
    );
    expect(edited.body).toBe('Edited /tmp/a.ts');
    expect(edited.editMeta).toEqual({ path: '/tmp/a.ts', revision: 'ab12cd34ef56', hunksApplied: 2 });
    expect(edited.readMeta).toBeNull();
    expect(edited.writeMeta).toBeNull();

    const written = splitFileIoMeta(
      `Wrote 42 bytes to /tmp/b.ts\n${footer('<<<write_meta>>>', '{"path":"/tmp/b.ts","revision":null,"bytes_written":42}')}`,
    );
    expect(written.body).toBe('Wrote 42 bytes to /tmp/b.ts');
    expect(written.writeMeta).toEqual({ path: '/tmp/b.ts', revision: null, bytesWritten: 42 });
    expect(written.readMeta).toBeNull();
    expect(written.editMeta).toBeNull();
  });

  it('should carry the written revision when the write meta records a real revision', () => {
    // The only other write sample ends with `revision: null`, which is also the
    // missing-field default — it cannot prove the non-null path is mapped.
    const written = splitFileIoMeta(
      `Wrote 42 bytes to /tmp/b.ts\n${footer('<<<write_meta>>>', '{"path":"/tmp/b.ts","revision":"9f8e7d6c5b4a39f8","bytes_written":42}')}`,
    );

    expect(written.body).toBe('Wrote 42 bytes to /tmp/b.ts');
    expect(written.writeMeta).toEqual({
      path: '/tmp/b.ts',
      revision: '9f8e7d6c5b4a39f8',
      bytesWritten: 42,
    });
  });

  it('should return the body unchanged for empty or footer-less text', () => {
    for (const text of ['', 'plain tool output', '1\tline one\n2\tline two\n']) {
      const split = splitFileIoMeta(text);
      expect(split.body).toBe(text);
      expect(split.readMeta).toBeNull();
      expect(split.editMeta).toBeNull();
      expect(split.writeMeta).toBeNull();
    }
  });

  it('should split a meta footer whose body was truncated mid-line', () => {
    const text = `1\tfirst\n2\tsecond\n3\tpartial li\n${footer('<<<read_meta>>>', READ_META_JSON)}`;
    const split = splitFileIoMeta(text);

    expect(split.body).toBe('1\tfirst\n2\tsecond\n3\tpartial li');
    expect(split.readMeta?.items).toHaveLength(1);
    expect(countReadBodyLines(split.body)).toBe(3);
  });
});

describe('parseRevisionMismatch', () => {
  // The engine's two conflict shapes (rust/crates/mirri-core/src/tools/edit.rs
  // and write.rs): a revision RESULT, not a footer.
  it('should parse expected and current revisions from a mismatch message', () => {
    const output =
      "revision_mismatch: Edit failed for 'src/a.ts' (revision aaaa1111, current bbbb2222). Re-Read and copy revision from <<<read_meta>>>.";

    expect(parseRevisionMismatch(output)).toEqual({ expected: 'aaaa1111', current: 'bbbb2222' });
  });

  it('should parse the file-does-not-exist variant', () => {
    const output =
      "revision_mismatch: Write failed for 'src/a.ts' (revision aaaa1111, file does not exist). Omit 'revision' to create a new file.";

    expect(parseRevisionMismatch(output)).toEqual({ expected: 'aaaa1111', current: null });
  });

  it('should return null for non-mismatch text', () => {
    expect(
      parseRevisionMismatch("Edit failed: hunk 1 'old_string' was not found in 'src/a.ts'"),
    ).toBeNull();
    expect(parseRevisionMismatch('')).toBeNull();
  });

  it('should return null when the mismatch revisions are not hex', () => {
    // Drifted or localized wording must fall back to the plain error body — a
    // half-parsed card would state a revision the engine never compared.
    const output =
      "revision_mismatch: Edit failed for 'src/a.ts' (revision zzzz9999, current bbbb2222). Re-Read and copy revision from <<<read_meta>>>.";

    expect(parseRevisionMismatch(output)).toBeNull();
  });
});

describe('countReadBodyLines', () => {
  it('should count only numbered non-empty lines when counting read body lines', () => {
    const body = [
      '--- a.ts ---',
      '1\tconst a = 1;',
      '2\t',
      '3\t   ',
      '',
      '--- b.ts ---',
      '12\tconst b = 2;',
      'Error: cannot read /tmp/missing.ts',
    ].join('\n');

    expect(countReadBodyLines(body)).toBe(2);
  });

  it('should return zero when the body has no numbered lines', () => {
    expect(countReadBodyLines('')).toBe(0);
    expect(countReadBodyLines('Error: cannot read /tmp/missing.ts')).toBe(0);
  });
});
