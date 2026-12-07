// A small Markdown renderer for agent replies. Everything is escaped before markup is added,
// and only http(s)/mailto links are kept.
(function () {
  "use strict";

  const ESCAPES = { "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" };
  const escapeHtml = (text) => String(text).replace(/[&<>"']/g, (c) => ESCAPES[c]);

  function safeUrl(url) {
    const trimmed = url.trim();
    return /^(https?:|mailto:)/i.test(trimmed) ? trimmed : null;
  }

  function link(url, label) {
    const safe = safeUrl(url);
    if (!safe) return label;
    return `<a href="${escapeHtml(safe)}" target="_blank" rel="noopener noreferrer">${label}</a>`;
  }

  function inline(source) {
    const codes = [];
    let text = source.replace(/(`+)([\s\S]*?[^`])\1(?!`)/g, (_, __, code) => {
      codes.push(code.trim() ? code.replace(/^ (.*) $/, "$1") : code);
      return `\u0000${codes.length - 1}\u0000`;
    });
    const links = [];
    const keep = (html) => {
      links.push(html);
      return `\u0001${links.length - 1}\u0001`;
    };
    text = text.replace(/!\[([^\]]*)\]\(([^)\s]+)(?:\s+"[^"]*")?\)/g, (_, alt, url) =>
      keep(link(url, escapeHtml(alt || url))),
    );
    text = text.replace(/\[([^\]]+)\]\(([^)\s]+)(?:\s+"[^"]*")?\)/g, (_, label, url) =>
      keep(link(url, inlineFormatting(escapeHtml(label)))),
    );
    text = text.replace(/(^|[\s(（])(https?:\/\/[^\s<>()（）]+[^\s<>()（）.,;:!?。，；：！？])/g, (_, before, url) =>
      before + keep(link(url, escapeHtml(url))),
    );
    text = inlineFormatting(escapeHtml(text));
    text = text.replace(/\u0001(\d+)\u0001/g, (_, index) => links[Number(index)]);
    return text.replace(/\u0000(\d+)\u0000/g, (_, index) => `<code>${escapeHtml(codes[Number(index)])}</code>`);
  }

  function inlineFormatting(text) {
    return text
      .replace(/\*\*([^*\n]+?)\*\*/g, "<strong>$1</strong>")
      .replace(/__([^_\n]+?)__/g, "<strong>$1</strong>")
      .replace(/(^|[^*\w])\*([^*\s][^*\n]*?)\*(?!\*)/g, "$1<em>$2</em>")
      .replace(/~~([^~\n]+?)~~/g, "<del>$1</del>");
  }

  const FENCE = /^\s{0,3}(`{3,}|~{3,})\s*([^`\s]*)/;
  const HEADING = /^\s{0,3}(#{1,6})\s+(.*?)\s*#*\s*$/;
  const RULE = /^\s{0,3}([-*_])(\s*\1){2,}\s*$/;
  const QUOTE = /^\s{0,3}>/;
  const LIST_ITEM = /^(\s*)([-*+]|\d{1,9}[.)])\s+(.*)$/;
  const TABLE_DIVIDER = /^\s*\|?\s*:?-{1,}:?\s*(\|\s*:?-{1,}:?\s*)*\|?\s*$/;

  const indentOf = (line) => line.match(/^\s*/)[0].replace(/\t/g, "    ").length;
  const isBlank = (line) => /^\s*$/.test(line);

  function isTable(lines, index) {
    return (
      lines[index].includes("|") &&
      index + 1 < lines.length &&
      lines[index + 1].includes("-") &&
      TABLE_DIVIDER.test(lines[index + 1])
    );
  }

  function startsBlock(lines, index) {
    const line = lines[index];
    return (
      FENCE.test(line) ||
      HEADING.test(line) ||
      RULE.test(line) ||
      QUOTE.test(line) ||
      LIST_ITEM.test(line) ||
      isTable(lines, index)
    );
  }

  function tableCells(line) {
    return line
      .trim()
      .replace(/^\|/, "")
      .replace(/\|$/, "")
      .split(/(?<!\\)\|/)
      .map((cell) => cell.trim().replace(/\\\|/g, "|"));
  }

  function renderTable(lines, index) {
    const header = tableCells(lines[index]);
    const aligns = tableCells(lines[index + 1]).map((cell) =>
      cell.startsWith(":") && cell.endsWith(":") ? "center" : cell.endsWith(":") ? "right" : "",
    );
    let next = index + 2;
    const rows = [];
    while (next < lines.length && lines[next].includes("|") && !isBlank(lines[next])) {
      rows.push(tableCells(lines[next]));
      next += 1;
    }
    const cell = (tag, text, column) => {
      const align = aligns[column] ? ` style="text-align:${aligns[column]}"` : "";
      return `<${tag}${align}>${inline(text || "")}</${tag}>`;
    };
    const head = header.map((text, column) => cell("th", text, column)).join("");
    const body = rows
      .map((row) => `<tr>${header.map((_, column) => cell("td", row[column], column)).join("")}</tr>`)
      .join("");
    return {
      html: `<div class="table"><table><thead><tr>${head}</tr></thead><tbody>${body}</tbody></table></div>`,
      next,
    };
  }

  function renderList(lines, start) {
    const first = lines[start].match(LIST_ITEM);
    const indent = indentOf(first[1]);
    const ordered = /\d/.test(first[2]);
    const items = [];
    let index = start;
    while (index < lines.length) {
      const line = lines[index];
      const item = line.match(LIST_ITEM);
      if (item && indentOf(item[1]) === indent && /\d/.test(item[2]) === ordered) {
        items.push([item[3]]);
        index += 1;
        continue;
      }
      if (item && indentOf(item[1]) < indent) break;
      if (isBlank(line)) {
        const following = lines[index + 1];
        if (following === undefined) break;
        const followingItem = following.match(LIST_ITEM);
        const continues =
          (!isBlank(following) && indentOf(following) > indent) ||
          (followingItem && indentOf(followingItem[1]) === indent);
        if (!continues) break;
        items[items.length - 1].push("");
        index += 1;
        continue;
      }
      if (indentOf(line) > indent) {
        items[items.length - 1].push(line.replace(/^\s*/, (space) => space.slice(Math.min(space.length, indent + 2))));
        index += 1;
        continue;
      }
      if (!startsBlock(lines, index)) {
        items[items.length - 1].push(line.trim());
        index += 1;
        continue;
      }
      break;
    }
    const tag = ordered ? "ol" : "ul";
    const startNumber = ordered ? parseInt(first[2], 10) : 1;
    const startAttribute = ordered && startNumber !== 1 ? ` start="${startNumber}"` : "";
    const body = items
      .map((itemLines) => {
        let content = itemLines.join("\n").replace(/\n+$/, "");
        let checkbox = "";
        const task = content.match(/^\[([ xX])\]\s+/);
        if (task) {
          checkbox = `<span class="task">${task[1] === " " ? "☐" : "☑"}</span> `;
          content = content.slice(task[0].length);
        }
        const nested = content.includes("\n");
        return `<li>${checkbox}${nested ? render(content) : inline(content)}</li>`;
      })
      .join("");
    return { html: `<${tag}${startAttribute}>${body}</${tag}>`, next: index };
  }

  function render(source) {
    const lines = String(source || "").replace(/\r\n?/g, "\n").split("\n");
    let html = "";
    let index = 0;
    while (index < lines.length) {
      const line = lines[index];
      const fence = line.match(FENCE);
      if (fence) {
        const marker = fence[1];
        const body = [];
        index += 1;
        while (index < lines.length && !lines[index].trim().startsWith(marker)) {
          body.push(lines[index]);
          index += 1;
        }
        index += 1;
        const language = fence[2] ? ` data-lang="${escapeHtml(fence[2])}"` : "";
        html += `<pre class="code"${language}><code>${escapeHtml(body.join("\n"))}</code></pre>`;
        continue;
      }
      if (isBlank(line)) {
        index += 1;
        continue;
      }
      const heading = line.match(HEADING);
      if (heading) {
        const level = Math.min(heading[1].length + 1, 6);
        html += `<h${level}>${inline(heading[2])}</h${level}>`;
        index += 1;
        continue;
      }
      if (RULE.test(line)) {
        html += "<hr>";
        index += 1;
        continue;
      }
      if (QUOTE.test(line)) {
        const body = [];
        while (index < lines.length && (QUOTE.test(lines[index]) || (!isBlank(lines[index]) && !startsBlock(lines, index)))) {
          body.push(lines[index].replace(/^\s{0,3}>\s?/, ""));
          index += 1;
        }
        html += `<blockquote>${render(body.join("\n"))}</blockquote>`;
        continue;
      }
      if (isTable(lines, index)) {
        const table = renderTable(lines, index);
        html += table.html;
        index = table.next;
        continue;
      }
      if (LIST_ITEM.test(line)) {
        const list = renderList(lines, index);
        html += list.html;
        index = list.next;
        continue;
      }
      const paragraph = [];
      while (index < lines.length && !isBlank(lines[index]) && (paragraph.length === 0 || !startsBlock(lines, index))) {
        paragraph.push(lines[index].trim());
        index += 1;
      }
      html += `<p>${paragraph.map(inline).join("<br>")}</p>`;
    }
    return html;
  }

  window.AdeMarkdown = { render, escapeHtml, inline };
})();
