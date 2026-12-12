#include <algorithm>
#include <array>
#include <cstdint>
#include <cstdlib>
#include <cstring>
#include <new>
#include <memory>
#include <string_view>
#include <unordered_map>
#include <vector>

#ifdef _WIN32
#define API extern "C" __declspec(dllexport)
#else
#define API extern "C" __attribute__((visibility("default")))
#endif

// All rasters passed by Python are contiguous. Results are rows of signed
// coordinates in the same discovery order as the interpreted scanner.
using Byte = uint8_t;
using Key = uint16_t;
using Rows = std::vector<int>;

static int *finish(const Rows &rows, int *length) {
    *length = static_cast<int>(rows.size());
    if (rows.empty())
        return nullptr;
    int *data = new int[rows.size()];
    std::copy(rows.begin(), rows.end(), data);
    return data;
}
API void scan_free(int *data) { delete[] data; }

struct Trie {
    std::array<int, 4096> roots{};
    struct Edge {
        uint64_t key = 0;
        int node = 0;
    };
    std::vector<Edge> edges;
    unsigned hash_shift = 63;
    std::vector<Byte> terminal{0}, anchor_prefix{0};
    std::vector<int> definitions{0};
    std::vector<int> offsets, glyph_choices;
    std::vector<Byte> variants;
    std::unordered_map<int, int> classes;
    int add_node() {
        terminal.push_back(0);
        anchor_prefix.push_back(0);
        definitions.push_back(0);
        return static_cast<int>(terminal.size()) - 1;
    }
    size_t slot(uint64_t key) const {
        return size_t((key * UINT64_C(11400714819323198485)) >> hash_shift);
    }
    void freeze(const std::unordered_map<uint64_t, int> &source) {
        size_t capacity = 2;
        while (capacity < 2 * source.size()) {
            capacity *= 2;
            --hash_shift;
        }
        edges.resize(capacity);
        for (const auto &entry : source) {
            size_t hit = slot(entry.first);
            while (edges[hit].node)
                hit = (hit + 1) & (capacity - 1);
            edges[hit] = {entry.first, entry.second};
        }
    }
    int child(int node, Key column) const {
        const uint64_t key = (static_cast<uint64_t>(node) << 12) | column;
        size_t hit = slot(key);
        while (edges[hit].node && edges[hit].key != key)
            hit = (hit + 1) & (edges.size() - 1);
        return edges[hit].node;
    }
};

API void *scan_font(const Key *packed, const Byte *widths, const Byte *anchors, int count) {
    try {
        Trie trie;
        std::unordered_map<uint64_t, int> source_edges;
        for (int i = 0; i < count; ++i) {
            int &root = trie.roots[*packed++];
            if (!root)
                root = trie.add_node();
            int node = root;
            trie.anchor_prefix[node] |= anchors[i];
            for (int j = 1; j < widths[i]; ++j) {
                int &dest = source_edges[(static_cast<uint64_t>(node) << 12) | *packed++];
                if (!dest)
                    dest = trie.add_node();
                node = dest;
                trie.anchor_prefix[node] |= anchors[i];
            }
            trie.terminal[node] = anchors[i] ? 2 : 1;
            trie.definitions[node] = i;
        }
        trie.freeze(source_edges);
        return new Trie(std::move(trie));
    } catch (const std::bad_alloc &) {
        return nullptr;
    }
}
API void scan_font_free(void *ptr) { delete static_cast<Trie *>(ptr); }

template<class Emit>
static void anchor_windows(const Byte *a, int h, int w, const Byte *colors, int count,
                           const Trie &trie, Emit emit) {
    std::vector<Key> columns(w), ends(w), anchors(w);
    std::vector<int> next(w + 1), right(w + 1), strength(w + 1);
    std::array<int, 256> x0, x1{}, y0, y1{};
    x0.fill(w);
    y0.fill(h);
    for (int y = 0; y < h; ++y)
        for (int x = 0; x < w; ++x) {
            const Byte color = a[y * w + x];
            x0[color] = std::min(x0[color], x);
            x1[color] = std::max(x1[color], x + 1);
            y0[color] = std::min(y0[color], y);
            y1[color] = y + 1;
        }
    for (int c = 0; c < count; ++c) {
        const int fg = colors[c], left = x0[fg], span = x1[fg] - left;
        if (span <= 0)
            continue;
        std::fill(columns.begin(), columns.begin() + span, 0);
        // Outside this palette index's bounds every column is blank.
        // A 12-row window extends from row-4 through row+7.
        const int first_row = std::max(0, y0[fg] - 7);
        const int last_row = std::min(h - 3, y1[fg] + 4);
        for (int y = std::max(0, first_row - 4); y < std::min(h, first_row + 8); ++y)
            for (int x = 0; x < span; ++x)
                columns[x] |= (a[y * w + left + x] == fg) << (y - first_row + 4);
        for (int row = first_row; row < last_row; ++row) {
            if (row != first_row) {
                const int bottom = row + 7;
                for (int x = 0; x < span; ++x)
                    columns[x] =
                        (columns[x] >> 1) | ((bottom < h && a[bottom * w + left + x] == fg) << 11);
            }
            // A compact glyph can extend a run but cannot start a
            // candidate without at least two standard anchor hits.
            int anchor_count = 0;
            for (int x = 0; x < span && anchor_count < 2; ++x) {
                int node = trie.roots[columns[x]];
                if (!columns[x])
                    continue;
                for (int end = x; trie.anchor_prefix[node] && end < std::min(span, x + 16); ++end) {
                    if (trie.terminal[node] == 2 && ++anchor_count == 2)
                        break;
                    node = end + 1 < span ? trie.child(node, columns[end + 1]) : 0;
                }
            }
            if (anchor_count < 2)
                continue;
            next[span] = span;
            for (int x = span - 1; x >= 0; --x) {
                next[x] = columns[x] ? x : next[x + 1];
                Key terminal = 0, anchored = 0;
                if (columns[x]) {
                    int node = trie.roots[columns[x]];
                    for (int end = x; node && end < std::min(span, x + 16); ++end) {
                        const int bit = 1 << (end - x);
                        if (trie.terminal[node])
                            terminal |= bit;
                        if (trie.terminal[node] == 2)
                            anchored |= bit;
                        if (end + 1 < span)
                            node = trie.child(node, columns[end + 1]);
                    }
                }
                ends[x] = terminal;
                anchors[x] = anchored;
            }
            for (int x = span - 1; x >= 0; --x) {
                right[x] = x;
                strength[x] = 0;
                for (int bits = ends[x], end = x + 1; bits; ++end, bits >>= 1) {
                    if (!(bits & 1))
                        continue;
                    int r = end, n = 0, at = next[end];
                    if (at < span && at - end <= 8) {
                        r = right[at];
                        n = strength[at];
                        if (!n && r == at)
                            r = end;
                    }
                    n += (anchors[x] >> (end - x - 1)) & 1;
                    if (r > right[x] || (r == right[x] && n > strength[x])) {
                        right[x] = r;
                        strength[x] = n;
                    }
                }
            }
            emit(fg, row, left, span, columns, right, strength);
        }
    }
}

API int *scan_anchors(const Byte *a, int h, int w, const Byte *colors, int count, const void *font,
                      int *length) {
    try {
        Rows out;
        anchor_windows(a, h, w, colors, count, *static_cast<const Trie *>(font),
            [&](int fg, int row, int left, int span, const auto &, const auto &right, const auto &strength) {
                for (int x = 0; x < span; ++x)
                    if (strength[x] >= 2)
                        out.insert(out.end(), {fg, row, left + x, left + right[x]});
            });
        return finish(out, length);
    } catch (const std::bad_alloc &) {
        *length = -1;
        return nullptr;
    }
}

// Return only groups for which the foreground, diagonal shadow, and flat
// background already agree. Overlap arbitration still runs in discovery order.
API int *scan_close(const Byte *a, int h, int w, const Byte *colors, int count, int *length) {
    try {
        Rows out;
        std::vector<Key> ink(w);
        for (int c = 0; c < count; ++c) {
            const int fg = colors[c];
            std::fill(ink.begin(), ink.end(), 0);
            for (int dy = 0; dy < 12; ++dy)
                for (int x = 0; x < w; ++x)
                    ink[x] |= (a[dy * w + x] == fg) << dy;
            for (int top = 0; top < h - 11; ++top) {
                if (top)
                    for (int x = 0; x < w; ++x)
                        ink[x] = (ink[x] >> 1) | ((a[(top + 11) * w + x] == fg) << 11);
                int first = -1, last = -1, cols = 0;
                auto emit = [&]() {
                    if (cols < 4)
                        return;
                    int end = std::min(w, last + 2), painted = 0;
                    for (int x = first; x < end; ++x)
                        painted |= ink[x];
                    int rows = 0, hi = 0, lo = 12;
                    for (int dy = 0; dy < 12; ++dy)
                        if (painted & (1 << dy)) {
                            ++rows;
                            hi = dy;
                            lo = std::min(lo, dy);
                        }
                    if (rows < 4)
                        return;
                    int shade = -1, base = -1, stop = std::min(h, top + hi + 2);
                    for (int y = top + lo; y < stop; ++y) {
                        const int bit = 1 << (y - top);
                        for (int x = first; x < end; ++x) {
                            if (ink[x] & bit)
                                continue;
                            int value = a[y * w + x];
                            int &expected = (x > first && (ink[x - 1] & (bit >> 1))) ? shade : base;
                            if (expected < 0)
                                expected = value;
                            if (expected != value)
                                return;
                        }
                    }
                    if (shade >= 0 && base >= 0 && shade != base && shade != fg && base != fg)
                        out.insert(out.end(), {fg, top, first, end, top + lo, stop, shade, base});
                };
                for (int x = 0; x < w; ++x) {
                    bool blocked = (top && a[(top - 1) * w + x] == fg) ||
                                   (top + 12 < h && a[(top + 12) * w + x] == fg);
                    if (blocked || (cols && ink[x] && x - last > 13)) {
                        emit();
                        cols = 0;
                    }
                    if (!blocked && ink[x]) {
                        if (!cols)
                            first = x;
                        last = x;
                        ++cols;
                    }
                }
                emit();
            }
        }
        return finish(out, length);
    } catch (const std::bad_alloc &) {
        *length = -1;
        return nullptr;
    }
}

static bool screen_field(const Byte *top, int stride, int origin, int period,
                         int first, int end, const void *font, std::vector<Byte> &scratch);

static int *scan_field_spans(const Byte *a, int h, int w, int period, const void *font, int *length) {
    try {
        Rows out;
        std::vector<int> edges(w), xs;
        std::vector<Byte> scratch;
        std::vector<std::array<int, 2>> groups;
        for (int y = 0; y < 16; ++y)
            for (int x = 0; x < w - period; ++x)
                edges[x] += a[y * w + x] != a[y * w + x + period];
        for (int y = 0; y <= h - 16; ++y) {
            const Byte *top = a + y * w;
            const Byte *bottom = top + 15 * w;
            if (y)
                for (int x = 0; x < w - period; ++x)
                    edges[x] +=
                        (bottom[x] != bottom[x + period]) - (top[x - w] != top[x - w + period]);
            int left = 0;
            for (int cut = period; cut <= w; ++cut) {
                if (cut < w && top[cut] == top[cut - period] && bottom[cut] == bottom[cut - period])
                    continue;
                int right = cut, prev = left, gap = 0, origin = left, n = 0;
                if (right - left >= 6) {
                    for (int col = left + period; col < right; ++col)
                        if (edges[col - period]) {
                            if (col - prev > gap) {
                                gap = col - prev;
                                origin = prev;
                            }
                            prev = col;
                            ++n;
                        }
                    if (right - prev > gap) {
                        gap = right - prev;
                        origin = prev;
                    }
                    if (n >= 2 && gap >= 2 * period) {
                        bool alternating = false;
                        for (int dy = 0; period == 2 && dy < 16; ++dy)
                            alternating |= top[dy * w + origin] != top[dy * w + origin + 1];
                        if (period == 1 || alternating) {
                            xs.clear();
                            groups.clear();
                            for (int x = left; x < right; ++x) {
                                int ref = origin + ((x - origin) & (period - 1));
                                for (int dy = 0; dy < 16; ++dy)
                                    if (top[dy * w + x] != top[dy * w + ref]) {
                                        xs.push_back(x);
                                        break;
                                    }
                            }
                            for (int i = 0; i < static_cast<int>(xs.size());) {
                                int j = i + 1;
                                while (j < static_cast<int>(xs.size()) && xs[j] - xs[j - 1] <= 13)
                                    ++j;
                                groups.push_back({i, j});
                                i = j;
                            }
                            for (int i = 0; i < static_cast<int>(groups.size()); ++i) {
                                int begin = groups[i][0], after = groups[i][1];
                                if (after - begin < 2)
                                    continue;
                                int first = xs[begin], end = xs[after - 1] + 1, rows = 0;
                                for (int dy = 0; dy < 16; ++dy) {
                                    for (int j = begin; j < after; ++j) {
                                        int x = xs[j], ref = origin + ((x - origin) & (period - 1));
                                        if (top[dy * w + x] != top[dy * w + ref]) {
                                            ++rows;
                                            break;
                                        }
                                    }
                                }
                                if (rows < 4 || rows > 14)
                                    continue;
                                if (font && !screen_field(top, w, origin, period, first, end, font, scratch))
                                    continue;
                                int lo = i ? (xs[begin - 1] + 1 + first) / 2 : left;
                                int hi = after < static_cast<int>(xs.size()) ? (end + xs[after]) / 2
                                                                             : right;
                                out.insert(out.end(), {y, left, right, origin, first - left,
                                                       end - left, lo, hi});
                            }
                        }
                    }
                }
                left = right;
            }
        }
        return finish(out, length);
    } catch (const std::bad_alloc &) {
        *length = -1;
        return nullptr;
    }
}

API int *scan_fields(const Byte *a, int h, int w, int period, int *length) {
    return scan_field_spans(a, h, w, period, nullptr, length);
}

API int *scan_screened_fields(const Byte *a, int h, int w, int period,
                              const void *font, int *length) {
    return scan_field_spans(a, h, w, period, font, length);
}

// A clipped first column can cast into column one; a dark baseline can hide
// the last ink row. Everywhere else the observed shadow must equal the cast.
API int *scan_cell_seeds(const Key *ink, const Key *shadows, const Byte *busy, int ny, int w,
                         int width, const Byte *lookup, int lookup_mask, int *length) {
    try {
        Rows out;
        std::vector<int> mismatches(w + 1), shaded(w + 1);
        uint32_t power = 1;
        for (int i = 0; i < width; ++i)
            power *= 65599u;
        for (int y = 0; y < ny; ++y) {
            const Key *cols = ink + y * w;
            const Key *sh = shadows + y * w;
            uint32_t hash = 0;
            for (int x = 0; x < w; ++x) {
                const int cast = x ? ((cols[x - 1] << 1) & ~cols[x]) : 0;
                mismatches[x + 1] = mismatches[x] + (((cast ^ sh[x]) & 2047) != 0);
                shaded[x + 1] = shaded[x] + (sh[x] != 0);
                hash = hash * 65599u + cols[x];
                if (x >= width)
                    hash -= power * cols[x - width];
                const int start = x + 1 - width;
                if (start < 0 || shaded[x + 1] == shaded[start] ||
                    mismatches[x + 1] != mismatches[start + 2] || busy[y * w + start + width / 2] ||
                    !lookup[hash & lookup_mask])
                    continue;
                if (cols[start] || cols[start + 1] || cols[start + 2] || cols[x] ||
                    cols[start + width / 2])
                    out.insert(out.end(), {y, start});
            }
        }
        return finish(out, length);
    } catch (const std::bad_alloc &) {
        *length = -1;
        return nullptr;
    }
}

// System slot selection is one vote for the complete region. Reject a tied
// glyph if equally near slots have distinguishable sampled colours.
API int scan_styles(const Byte *tables, int atlases, const Byte *coords, const Byte *rgb,
                    const int *offsets, int glyphs, int *chosen) {
    try {
        std::vector<int> slots(glyphs);
        int best = -1, most = -1, most_exact = 0;
        int64_t least_error = 0;
        for (int atlas = 0; atlas < atlases; ++atlas) {
            const Byte *table = tables + atlas * 20 * 256 * 3;
            int covered = 0, exact = 0;
            int64_t error = 0;
            for (int g = 0; g < glyphs; ++g) {
                int winner = -1, winner_exact = 0;
                int64_t min_error = INT64_MAX;
                bool tied = false;
                for (int slot = 0; slot < 20; ++slot) {
                    const Byte *style = table + slot * 256 * 3;
                    int64_t e = 0;
                    int matches = 0;
                    for (int i = offsets[g]; i < offsets[g + 1]; ++i) {
                        const Byte *color = style + 3 * coords[i];
                        int r = std::abs(int(color[0]) - rgb[3 * i]);
                        int v = std::abs(int(color[1]) - rgb[3 * i + 1]);
                        int b = std::abs(int(color[2]) - rgb[3 * i + 2]);
                        if (std::max({r, v, b}) > 8) {
                            e = INT64_MAX;
                            break;
                        }
                        e += r + v + b;
                        if (e > min_error)
                            break;
                        matches += !(r | v | b);
                    }
                    if (e == INT64_MAX || e > min_error)
                        continue;
                    if (e < min_error) {
                        winner = slot;
                        winner_exact = matches;
                        min_error = e;
                        tied = false;
                    } else if (!tied) {
                        for (int i = offsets[g]; i < offsets[g + 1]; ++i) {
                            int pos = 3 * coords[i];
                            if (std::memcmp(style + pos, table + winner * 256 * 3 + pos, 3)) {
                                tied = true;
                                break;
                            }
                        }
                    }
                }
                slots[g] = tied ? -1 : winner;
                if (slots[g] >= 0) {
                    covered += offsets[g + 1] - offsets[g];
                    exact += winner_exact;
                    error += min_error;
                }
            }
            if (covered > most ||
                (covered == most &&
                 (exact > most_exact || (exact == most_exact && error < least_error)))) {
                best = atlas;
                most = covered;
                most_exact = exact;
                least_error = error;
                std::copy(slots.begin(), slots.end(), chosen);
            }
        }
        return best;
    } catch (const std::bad_alloc &) {
        return -2;
    }
}

// A state is the least-cost suffix for the pen position at this ink column.
// Keep its successor by index instead of copying the whole decoded suffix.
struct SpacedStep {
    std::array<int, 6> glyph; // code point, pen, left, end, advance, spaces
    int cost;
    int next;
};

static bool spaced_less(const SpacedStep &a, const SpacedStep &b,
                        const std::vector<SpacedStep> &steps) {
    if (a.cost != b.cost)
        return a.cost < b.cost;
    if (a.glyph != b.glyph)
        return a.glyph < b.glyph;
    int i = a.next, j = b.next;
    while (i != j && i >= 0 && j >= 0) {
        if (steps[i].glyph != steps[j].glyph)
            return steps[i].glyph < steps[j].glyph;
        i = steps[i].next;
        j = steps[j].next;
    }
    return i < 0 && j >= 0;
}

struct SpacedMemo {
    uint64_t row = 0;
    int end = 0;
    std::vector<SpacedStep> steps;
    std::vector<std::array<int, 2>> ranges;
};

static int *spaced_scan(const int *ink, int count, const int *offsets, const int *edges,
                        int origin, int allow_variant, bool compact, uint64_t row, int width, int *length) {
    try {
        *length = 0;
        if (count < 2)
            return nullptr;  // one ink column cannot contain two partitioned glyphs
        static thread_local SpacedMemo recent[2];
        SpacedMemo local;
        SpacedMemo &memo = row ? recent[allow_variant != 0] : local;
        const int last = ink[count - 1] + 1;
        if (memo.row != row || memo.end != last) {
            memo.row = row;
            memo.end = last;
            memo.steps.clear();
            memo.ranges.assign(width, {-1, -1});
        }
        auto &steps = memo.steps;
        size_t keep = steps.size();
        std::vector<std::array<int, 2>> bounds(count);
        std::array<int, 16> pens;
        for (int i = count - 1; i >= 0; --i) {
            const int left = ink[i];
            // At this distance no bearing can cross the candidate's origin.
            const bool reusable = row && left - origin >= 16;
            if (reusable && memo.ranges[left][0] >= 0) {
                bounds[i] = memo.ranges[left];
                continue;
            }
            const int begin = static_cast<int>(steps.size());
            pens.fill(-1);
            int following = i + 1;
            for (const int *edge = edges + offsets[left] * 6;
                 edge < edges + offsets[left + 1] * 6; edge += 6) {
                const int end = edge[0], variant = edge[1], bearing = edge[3], advance = edge[4];
                if (end > last)
                    break;
                const int pen = left - bearing;
                if ((variant && !allow_variant) || (pen < origin && i))
                    continue;
                while (following < count && ink[following] < end)
                    ++following;
                const int low = following < count ? bounds[following][0] : -1;
                const int high = following < count ? bounds[following][1] : 0;
                for (int next = low; next < high; ++next) {
                    const int next_pen = next < 0 ? end : steps[next].glyph[1];
                    const int gap = next_pen - pen - advance;
                    if (next >= 0 && (compact ? next_pen <= pen : gap < -4))
                        continue;
                    const int spaces = next >= 0 && gap >= 6 ? gap / 6 : 0;
                    const int cost = 12 + edge[5] + variant * 6 +
                        (next < 0 ? 0 : steps[next].cost + std::abs(gap - spaces * 6));
                    SpacedStep candidate{{edge[2], pen, left, end, advance, spaces}, cost, next};
                    int &slot = pens[bearing];
                    if (slot < 0) {
                        slot = static_cast<int>(steps.size());
                        steps.push_back(candidate);
                    } else if (spaced_less(candidate, steps[slot], steps)) {
                        steps[slot] = candidate;
                    }
                }
            }
            bounds[i] = {begin, static_cast<int>(steps.size())};
            if (reusable) {
                memo.ranges[left] = bounds[i];
                keep = steps.size();
            }
        }
        if (bounds[0][0] == bounds[0][1]) {
            steps.resize(keep);
            return nullptr;
        }
        int winner = bounds[0][0];
        for (int i = winner + 1; i < bounds[0][1]; ++i)
            if (spaced_less(steps[i], steps[winner], steps))
                winner = i;
        Rows out;
        for (; winner >= 0; winner = steps[winner].next) {
            auto glyph = steps[winner].glyph;
            for (int i = 1; i <= 3; ++i)
                glyph[i] -= origin;
            out.insert(out.end(), glyph.begin(), glyph.end());
        }
        steps.resize(keep);
        return finish(out, length);
    } catch (const std::bad_alloc &) {
        *length = -1;
        return nullptr;
    }
}

API int *scan_spaced(const int *ink, int count, const int *offsets, const int *edges,
                     int origin, int allow_variant, int *length) {
    return spaced_scan(ink, count, offsets, edges, origin, allow_variant, true, 0, 0, length);
}

API int *scan_spaced_cached(const int *ink, int count, const int *offsets, const int *edges,
                            int origin, int allow_variant, uint64_t row, int width, int *length) {
    return spaced_scan(ink, count, offsets, edges, origin, allow_variant, true, row, width, length);
}

API void scan_repeated_rows(const Byte *a, int h, int w, int period,
                            Byte *clean, Byte *valid, Byte *distinctive) {
    for (int y = 0; y < h; ++y) {
        const Byte *row = a + y * w;
        Byte *paint = clean + y * w;
        int start = 0, best = 0, run = 0;
        for (int x = 0; x < w - period; ++x) {
            run = row[x] == row[x + period] ? run + 1 : 0;
            if (run > best) {
                best = run;
                start = x + 1 - run;
            }
        }
        valid[y] = distinctive[y] = 0;
        if (best < period) {
            std::memcpy(paint, row, w);
            continue;
        }
        const Byte *tile = row + start;
        int phase = (period - start % period) % period, equal = 0;
        for (int x = 0; x < w; ++x) {
            paint[x] = tile[phase];
            equal += paint[x] == row[x];
            if (++phase == period)
                phase = 0;
        }
        valid[y] = equal * 2 > w;
        distinctive[y] = period == 1 ||
            std::memcmp(tile, tile + period / 2, period / 2) != 0;
    }
}

static Rows shadow_colors(const Byte *pixels, int py, int px,
                          const Byte *mask, int my, int mx, int width, int visible) {
    std::array<bool, 256> colors{};
    int last = 0;
    for (int y = 0; y < 16; ++y)
        for (int x = 0; x < width; ++x)
            if (mask[y * my + x * mx]) {
                last = pixels[y * py + x * px];
                if (visible < 16)
                    colors[last] = true;
            }
    if (visible >= 16)
        colors[last] = true;
    const int cutoff = visible < 0 ? std::max(0, visible + 16) : std::min(16, visible);
    Rows out;
    for (int color = 0; color < 256; ++color) {
        if (!colors[color])
            continue;
        auto exact = [&](int stop) {
            for (int y = 0; y < 16; ++y)
                for (int x = 0; x < width; ++x) {
                    const bool covered = mask[y * my + x * mx] != 0;
                    const bool paint = covered && pixels[y * py + x * px] == color;
                    const bool cast = (!covered || paint) && y && x && y < stop &&
                        mask[(y - 1) * my + (x - 1) * mx] &&
                        pixels[(y - 1) * py + (x - 1) * px] != color;
                    if (paint != cast)
                        return false;
                }
            return true;
        };
        if (exact(cutoff)) {
            out.push_back(color);
            continue;
        }
        if (cutoff <= 14)
            continue;
        bool clear = true;
        for (int y : {0, 1, 14, 15})
            for (int x = 0; x < width; ++x)
                if (mask[y * my + x * mx] && pixels[y * py + x * px] != color)
                    clear = false;
        if (clear && exact(14))
            out.push_back(color);
    }
    return out;
}

API int *scan_shadow_colors(const Byte *pixels, int py, int px,
                            const Byte *mask, int my, int mx,
                            int width, int visible, int *length) {
    try {
        return finish(shadow_colors(pixels, py, px, mask, my, mx, width, visible), length);
    } catch (const std::bad_alloc &) {
        *length = -1;
        return nullptr;
    }
}

API int *scan_mixed_groups(const Byte *a, const Byte *different, const Byte *starts, int h, int w,
                           const int *symbols, int symbols_count, int *length) {
    try {
        Rows out;
        std::vector<Key> columns(w);
        std::vector<int> marked;
        for (int y = 0; y < 14; ++y)
            for (int x = 0; x < w; ++x)
                columns[x] |= Key(different[y * w + x]) << y;
        // 'a' is the raster. The caller only reads rows which proved to be
        // background-valid for this period.
        for (int y = 0; y <= h - 14; ++y) {
            if (y)
                for (int x = 0; x < w; ++x)
                    columns[x] = (columns[x] >> 1) | (Key(different[(y + 13) * w + x]) << 13);
            if (!starts[y])
                continue;
            marked.clear();
            for (int x = 0; x < w; ++x)
                if (columns[x])
                    marked.push_back(x);
            for (size_t i = 0; i < marked.size();) {
                size_t j = i + 1;
                while (j < marked.size() && marked[j] - marked[j - 1] <= 13)
                    ++j;
                const size_t first = i;
                i = j;
                if (j - first < 3)
                    continue;
                const int left = marked[first], right = marked[j - 1] + 1;
                std::array<uint64_t, 4> previous{};
                int part_left = -1, part_right = -1;
                auto emit = [&]() {
                    if (part_left < 0)
                        return;
                    out.insert(out.end(), {y, left, right, part_left, part_right});
                };
                out.insert(out.end(), {y, left, right, -1, -1});
                for (size_t u = first; u < j;) {
                    const int l = marked[u++];
                    int r = l + 1;
                    while (u < j && marked[u] == r) {
                        ++r;
                        ++u;
                    }
                    bool border = false;
                    for (int x = l; x < r; ++x)
                        border |= columns[x] == 16383;
                    for (int z = 0; z < symbols_count && !border; ++z) {
                        const int sx = symbols[z * 2], tx = symbols[z * 2 + 1];
                        border = left < tx && tx < right && (!columns[tx - 1] || !columns[tx])
                            && sx <= l && r <= tx;
                    }
                    if (border) {
                        previous.fill(0);
                        continue;
                    }
                    std::array<uint64_t, 4> colors{};
                    for (int x = l; x < r; ++x)
                        for (int dy = 0; dy < 14; ++dy)
                            if (columns[x] & (1 << dy)) {
                                Byte color = a[(y + dy) * w + x];
                                colors[color >> 6] |= uint64_t(1) << (color & 63);
                            }
                    bool prior = false, subset = true, superset = true;
                    int shared = 0;
                    for (int k = 0; k < 4; ++k) {
                        prior |= previous[k] != 0;
                        subset &= (colors[k] & ~previous[k]) == 0;
                        superset &= (previous[k] & ~colors[k]) == 0;
                        const uint64_t both = previous[k] & colors[k];
                        if (both)
                            shared += (both & (both - 1)) ? 2 : 1;
                    }
                    if (part_left >= 0 && prior && (shared > 1 || subset || superset)) {
                        part_right = r;
                    } else {
                        emit();
                        part_left = l;
                        part_right = r;
                    }
                    previous = colors;
                }
                emit();
            }
        }
        return finish(out, length);
    } catch (const std::bad_alloc &) {
        *length = -1;
        return nullptr;
    }
}

struct PrefixFont {
    std::unordered_map<uint64_t, int> bearings;
    std::vector<Byte> tracked;
};

API void *scan_prefix_font(const uint64_t *keys, const int *bearings, int count,
                           const Byte *tracked) {
    try {
        PrefixFont index;
        index.bearings.reserve(count);
        for (int i = 0; i < count; ++i)
            index.bearings.emplace(keys[i], bearings[i]);
        index.tracked.assign(tracked, tracked + 65536);
        return new PrefixFont(std::move(index));
    } catch (const std::bad_alloc &) {
        return nullptr;
    }
}

API void scan_prefix_font_free(const void *font) { delete static_cast<const PrefixFont *>(font); }

API int *scan_line_shapes(const Byte *pixels, int py, int px, const Byte *mask, int my, int mx,
                           int width, int visible, const void *font, int *length) {
    try {
        const auto &index = *static_cast<const PrefixFont *>(font);
        Key covered_rows = 0;
        for (int y = 0; y < 16; ++y)
            for (int x = 0; x < width; ++x)
                if (mask[y * my + x * mx]) {
                    covered_rows |= Key(1) << y;
                    break;
                }
        int rows = 0;
        for (Key bits = covered_rows; bits; bits &= bits - 1)
            ++rows;
        if (rows < 4 || rows > 14) {
            *length = 0;
            return nullptr;
        }
        auto in = [&](int y, int x, int shadow) {
            return mask[y * my + x * mx] && pixels[y * py + x * px] != shadow;
        };
        auto origins = [&](int shadow) {
            int out = 0;
            for (int cols = 1; cols <= std::min(3, width); ++cols) {
                uint64_t key = uint64_t(cols) << 48;
                for (int y = 0; y < 16; ++y)
                    for (int x = 0; x < cols; ++x)
                        if (in(y, x, shadow))
                            key |= uint64_t(1) << (y * cols + x);
                const auto it = index.bearings.find(key);
                if (it != index.bearings.end())
                    out |= it->second;
            }
            return out;
        };
        Rows result;
        if (const int direct = origins(-1))
            result.insert(result.end(), {-1, direct, 0});
        for (int shadow : shadow_colors(pixels, py, px, mask, my, mx, width, visible)) {
            int positions = origins(shadow);
            bool tracked = false;
            for (int x = 0; x < width; ++x) {
                Key column = 0;
                for (int y = 0; y < 16; ++y)
                    column = Key((column << 1) | in(y, x, shadow));
                if (column) {
                    tracked = index.tracked[column] != 0;
                    break;
                }
            }
            if (positions || tracked)
                result.insert(result.end(), {shadow, positions, int(tracked)});
        }
        return finish(result, length);
    } catch (const std::bad_alloc &) {
        *length = -1;
        return nullptr;
    }
}

API int *scan_stroke_row(const Byte *band, int width, const void *font, int *length) {
    try {
        const auto &trie = *static_cast<const Trie *>(font);
        std::vector<Key> columns(width);
        for (int y = 0; y < 12; ++y)
            for (int x = 0; x < width; ++x)
                columns[x] |= Key(band[(y + 2) * width + x] != 0) << y;
        Rows out;
        for (int left = 0; left < width; ++left) {
            if (!columns[left])
                continue;
            int node = trie.roots[columns[left]];
            for (int end = left; node && end < std::min(width, left + 16); ++end) {
                if (trie.terminal[node])
                    out.insert(out.end(), {left, end + 1, trie.definitions[node]});
                if (end + 1 < width)
                    node = trie.child(node, columns[end + 1]);
            }
        }
        return finish(out, length);
    } catch (const std::bad_alloc &) {
        *length = -1;
        return nullptr;
    }
}

struct FullFont {
    struct Match { int begin, end, variant; };
    std::vector<char> packed;
    std::vector<Byte> widths;
    std::unordered_map<std::string_view, Match> strokes;
    std::vector<int> definitions;
};

API void *scan_full_font(const Byte *packed, const Byte *widths, const int *offsets,
                         const int *defs, const Byte *variants, int count) {
    try {
        FullFont font;
        font.strokes.reserve(count);
        font.widths.assign(widths, widths + count);
        std::sort(font.widths.rbegin(), font.widths.rend());
        font.widths.erase(std::unique(font.widths.begin(), font.widths.end()), font.widths.end());
        font.definitions.assign(defs, defs + offsets[count] * 4);
        size_t size = 0;
        for (int i = 0; i < count; ++i)
            size += widths[i] * 2;
        font.packed.assign(packed, packed + size);
        size_t start = 0;
        for (int i = 0; i < count; ++i) {
            const size_t width = widths[i] * 2;
            font.strokes.emplace(std::string_view(font.packed.data() + start, width),
                                 FullFont::Match{offsets[i], offsets[i + 1], variants[i]});
            start += width;
        }
        return new FullFont(std::move(font));
    } catch (const std::bad_alloc &) {
        return nullptr;
    }
}

API void scan_full_font_free(const void *font) { delete static_cast<const FullFont *>(font); }

API int *scan_full_line(const char *packed, int width, const void *font, int compact,
                        int allow_variant, int *length) {
    try {
        const auto &index = *static_cast<const FullFont *>(font);
        Rows columns, edges;
        std::vector<int> offsets(width + 1);
        for (int x = 0; x < width; ++x) {
            offsets[x] = static_cast<int>(edges.size()) / 6;
            if (!(packed[x * 2] || packed[x * 2 + 1]))
                continue;
            columns.push_back(x);
            for (int end = x + 1; end <= std::min(width, x + 16); ++end) {
                if (!(packed[end * 2 - 2] || packed[end * 2 - 1]))
                    continue;
                const auto it = index.strokes.find(std::string_view(packed + x * 2, (end - x) * 2));
                if (it == index.strokes.end())
                    continue;
                const auto &m = it->second;
                for (int j = m.begin; j < m.end; ++j) {
                    const int *def = index.definitions.data() + j * 4;
                    edges.insert(edges.end(), {end, m.variant, def[0], def[1], def[2], def[3]});
                }
            }
        }
        offsets[width] = static_cast<int>(edges.size()) / 6;
        if (edges.empty()) {
            *length = 0;
            return nullptr;
        }
        return spaced_scan(columns.data(), static_cast<int>(columns.size()), offsets.data(),
                           edges.data(), 0, allow_variant, compact != 0, 0, 0, length);
    } catch (const std::bad_alloc &) {
        *length = -1;
        return nullptr;
    }
}

API int *scan_fixed_line(const char *packed, int width, const void *font, int *length) {
    try {
        const auto &index = *static_cast<const FullFont *>(font);
        int last = width - 1;
        while (last >= 0 && !(packed[last * 2] || packed[last * 2 + 1]))
            --last;
        *length = 0;
        if (last < 0)
            return nullptr;
        const int limit = std::min(width + 12, last + 16);
        std::vector<char> data((width + 12) * 2);
        std::memcpy(data.data(), packed, width * 2);
        std::vector<int> nonempty(limit + 1);
        for (int x = 0; x < limit; ++x)
            nonempty[x + 1] = nonempty[x] + (data[x * 2] || data[x * 2 + 1]);
        struct Cell { int code = -1, advance = 0; };
        std::vector<Cell> paths(limit + 1);
        for (int x = last + 1; x <= limit; ++x)
            paths[x].code = 0;
        for (int x = last; x >= 0; --x) {
            int matches = 0;
            Cell candidate;
            bool one_cell = true, same_ascii = true;
            int ascii = 0;
            for (const int advance : index.widths) {
                const int stop = x + advance;
                if (stop > limit || paths[stop].code < 0)
                    continue;
                if (matches && nonempty[stop] == nonempty[x])
                    continue;
                const auto found = index.strokes.find(
                    std::string_view(data.data() + x * 2, advance * 2));
                if (found == index.strokes.end())
                    continue;
                const int code = index.definitions[found->second.begin * 4];
                int base = code >= 0xff01 && code <= 0xff5e ? code - 0xfee0 : code;
                if (!matches)
                    ascii = base;
                ++matches;
                one_cell &= paths[stop].code == 0;
                same_ascii &= base == ascii;
                candidate = {code, advance};  // descending width; the last is most compact
            }
            if (matches == 1 || (matches > 1 && one_cell && same_ascii &&
                                 candidate.code >= 0x21 && candidate.code <= 0x7e))
                paths[x] = candidate;
        }
        if (paths[0].code < 0)
            return nullptr;
        Rows out;
        for (int x = 0; paths[x].advance; x += paths[x].advance)
            out.insert(out.end(), {paths[x].code, x, paths[x].advance});
        return finish(out, length);
    } catch (const std::bad_alloc &) {
        *length = -1;
        return nullptr;
    }
}

static bool screen_field(const Byte *top, int stride, int origin, int period,
                         int first, int end, const void *font, std::vector<Byte> &scratch) {
    const int width = end - first;
    scratch.resize(width * 16);
    for (int y = 0; y < 16; ++y) {
        const Byte *line = top + y * stride;
        for (int x = first; x < end; ++x)
            scratch[y * width + x - first] = line[x] != line[origin + ((x - origin) & (period - 1))];
    }
    int length = 0;
    int *result = scan_line_shapes(top + first, stride, 1, scratch.data(), width, 1,
                                  width, 16, font, &length);
    delete[] result;
    if (length < 0)
        throw std::bad_alloc();
    return length > 0;
}

API int scan_annotate_anchors(void *font, const int *offsets, const int *defs,
                              const Byte *variants, int count) {
    try {
        auto &t = *static_cast<Trie *>(font);
        t.offsets.assign(offsets, offsets + count + 1);
        t.glyph_choices.assign(defs, defs + 5 * offsets[count]);
        t.variants.assign(variants, variants + count);
        for (int i = 0; i < offsets[count]; ++i)
            t.classes.emplace(defs[i * 5], defs[i * 5 + 4]);
        return 1;
    } catch (const std::bad_alloc &) {
        return 0;
    }
}

// Return only anchored runs which already pass the text/language tests.
// Python still checks the original palette, accepts overlaps and lays out the cells.
API int *scan_qualified_anchors(const Byte *a, int h, int w, const Byte *colors, int count,
                                 const void *font, int *length) {
    try {
        const auto &t = *static_cast<const Trie *>(font);
        Rows out, edges, ink, japanese;
        std::vector<int> offsets(w + 1), native_widths(w);
        static thread_local uint64_t token = uint64_t(1) << 63;
        anchor_windows(a, h, w, colors, count, t,
          [&](int fg, int row, int base, int span, const auto &window, const auto &right, const auto &strength) {
            // The rolling colour window is identical to the one needed to
            // match proved glyphs. Do not rebuild twelve rows per candidate.
            if (std::none_of(strength.begin(), strength.begin() + span,
                             [](int value) { return value >= 2; }))
                return;
            const int last = base + span;
            auto column = [&](int x) -> Key { return x >= base && x < last ? window[x - base] : 0; };
            ++token;
            edges.clear();
            ink.clear();
            japanese.clear();
            std::fill(native_widths.begin() + base, native_widths.begin() + last, 0);
            for (int x = base; x < last; ++x) {
                offsets[x] = int(edges.size()) / 6;
                if (!column(x))
                    continue;
                ink.push_back(x);
                bool has_japanese = false;
                int node = t.roots[column(x)];
                for (int stop = x; node && stop < std::min(w, x + 16); ++stop) {
                    if (t.terminal[node]) {
                        const int index = t.definitions[node];
                        const int variant = t.variants[index];
                        if (!variant)
                            native_widths[x] |= 1 << (stop - x);
                        for (int p = t.offsets[index]; p < t.offsets[index + 1]; ++p) {
                            const int *c = t.glyph_choices.data() + p * 5;
                            edges.insert(edges.end(), {stop + 1, variant, c[0], c[1], c[2], c[3]});
                            has_japanese |= (c[4] & 2) != 0;
                        }
                    }
                    node = stop + 1 < w ? t.child(node, column(stop + 1)) : 0;
                }
                if (has_japanese)
                    japanese.push_back(x);
            }
            offsets[last] = int(edges.size()) / 6;
            for (int candidate = 0; candidate < span; ++candidate) {
                if (strength[candidate] < 2)
                    continue;
                const int left = base + candidate, end = base + right[candidate];
                int x = std::max(0, left - 2);
                for (int k = left - 1; k >= x; --k)
                    if (column(k)) {
                        x = k + 1;
                        break;
                    }
                auto jp = std::lower_bound(japanese.begin(), japanese.end(), x);
                if (jp == japanese.end() || *jp >= end)
                    continue;
                const auto lo = std::lower_bound(ink.begin(), ink.end(), x);
                const auto hi = std::lower_bound(lo, ink.end(), end);
                if (hi - lo < 2)
                    continue;
                for (int variant = 0; variant <= 1; ++variant) {
                    int n = 0;
                    std::unique_ptr<int[]> path(spaced_scan(&*lo, int(hi - lo), offsets.data(),
                        edges.data(), x, variant, true, token, w, &n));
                    if (n < 0)
                        throw std::bad_alloc();
                    if (!n)
                        continue;
                    int alnum = 0, standard = 0;
                    bool language = false;
                    for (int k = 0; k < n; k += 6) {
                        const int flags = t.classes.at(path[k]);
                        if (flags & 1) {
                            ++alnum;
                            standard += (native_widths[x + path[k+2]] >> (path[k+3] - path[k+2] - 1)) & 1;
                        }
                        language |= (flags & 2) != 0;
                    }
                    if (alnum < 2 || (variant && standard * 2 <= alnum))
                        continue;
                    if (language) {
                        out.insert(out.end(), {fg, row, left, end, x, n});
                        out.insert(out.end(), path.get(), path.get() + n);
                    }
                    break;
                }
            }
          });
        return finish(out, length);
    } catch (const std::bad_alloc &) {
        *length = -1;
        return nullptr;
    }
}
