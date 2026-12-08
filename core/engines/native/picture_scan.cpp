#include <algorithm>
#include <array>
#include <cstdint>
#include <cstdlib>
#include <cstring>
#include <new>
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
    std::unordered_map<uint64_t, int> edges;
    std::vector<Byte> terminal{0};
    int add_node() {
        terminal.push_back(0);
        return static_cast<int>(terminal.size()) - 1;
    }
    int child(int node, Key column) const {
        auto it = edges.find((static_cast<uint64_t>(node) << 12) | column);
        return it == edges.end() ? 0 : it->second;
    }
};

API void *scan_font(const Key *packed, const Byte *widths, const Byte *anchors, int count) {
    try {
        Trie trie;
        for (int i = 0; i < count; ++i) {
            int &root = trie.roots[*packed++];
            if (!root)
                root = trie.add_node();
            int node = root;
            for (int j = 1; j < widths[i]; ++j) {
                int &dest = trie.edges[(static_cast<uint64_t>(node) << 12) | *packed++];
                if (!dest)
                    dest = trie.add_node();
                node = dest;
            }
            trie.terminal[node] = anchors[i] ? 2 : 1;
        }
        return new Trie(std::move(trie));
    } catch (const std::bad_alloc &) {
        return nullptr;
    }
}
API void scan_font_free(void *ptr) { delete static_cast<Trie *>(ptr); }

API int *scan_anchors(const Byte *a, int h, int w, const Byte *colors, int count, const void *font,
                      int *length) {
    try {
        const auto &trie = *static_cast<const Trie *>(font);
        Rows out;
        std::vector<Key> columns(w), ends(w), anchors(w);
        std::vector<int> next(w + 1), right(w + 1), strength(w + 1);
        for (int c = 0; c < count; ++c) {
            const int fg = colors[c];
            std::fill(columns.begin(), columns.end(), 0);
            // First band begins at y=-4. Bits outside the image are blank.
            for (int y = 0; y < 8; ++y)
                for (int x = 0; x < w; ++x)
                    columns[x] |= (a[y * w + x] == fg) << (y + 4);
            for (int row = 0; row < h - 3; ++row) {
                if (row) {
                    const int bottom = row + 7;
                    for (int x = 0; x < w; ++x)
                        columns[x] =
                            (columns[x] >> 1) | ((bottom < h && a[bottom * w + x] == fg) << 11);
                }
                int anchor_count = 0;
                next[w] = w;
                for (int x = w - 1; x >= 0; --x) {
                    next[x] = columns[x] ? x : next[x + 1];
                    Key terminal = 0, anchored = 0;
                    if (columns[x]) {
                        int node = trie.roots[columns[x]];
                        for (int end = x; node && end < std::min(w, x + 16); ++end) {
                            const int bit = 1 << (end - x);
                            if (trie.terminal[node])
                                terminal |= bit;
                            if (trie.terminal[node] == 2) {
                                anchored |= bit;
                                ++anchor_count;
                            }
                            if (end + 1 < w)
                                node = trie.child(node, columns[end + 1]);
                        }
                    }
                    ends[x] = terminal;
                    anchors[x] = anchored;
                }
                if (anchor_count < 2)
                    continue;
                for (int x = w - 1; x >= 0; --x) {
                    right[x] = x;
                    strength[x] = 0;
                    for (int bits = ends[x], end = x + 1; bits; ++end, bits >>= 1) {
                        if (!(bits & 1))
                            continue;
                        int r = end, n = 0, at = next[end];
                        if (at < w && at - end <= 8) {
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
                for (int x = 0; x < w; ++x)
                    if (strength[x] >= 2)
                        out.insert(out.end(), {fg, row, x, right[x]});
            }
        }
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

API int *scan_fields(const Byte *a, int h, int w, int period, int *length) {
    try {
        Rows out;
        std::vector<int> edges(w), xs;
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
