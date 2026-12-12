"""Conservative role detection for RPG Maker's runtime bitmap character banks."""

from collections import defaultdict
from io import BytesIO


def _ber(stream):
    result = 0
    for _ in range(5):
        digit = stream.read(1)
        if not digit:
            raise EOFError
        result = (result << 7) | (digit[0] & 0x7f)
        if digit[0] < 0x80:
            return result
    raise ValueError("invalid LCF integer")


def _chunks(stream):
    while tag := _ber(stream):
        length = _ber(stream)
        value = stream.read(length)
        if len(value) != length:
            raise EOFError
        yield tag, value


def _common_scripts(data):
    stream = BytesIO(data)
    if _ber(stream) != 11 or stream.read(11) != b"LcfDataBase":
        return
    for tag, data in _chunks(stream):
        if tag != 0x19:  # Database common events
            continue
        bank = BytesIO(data)
        events = _ber(bank)
        if events > 100_000:
            return
        for _ in range(events):
            event = _ber(bank)
            for tag, value in _chunks(bank):
                if tag == 0x16 and value:  # Common event's command list
                    yield event, BytesIO(value)
        return


def _commands(stream):
    while op := _ber(stream):
        _ber(stream)  # Indentation
        size = _ber(stream)
        name = stream.read(size)
        if len(name) != size:
            raise EOFError
        count = _ber(stream)
        if count > 4096:
            raise ValueError("invalid LCF event parameters")
        params = tuple(_ber(stream) for _ in range(count))
        yield op, name, params


def _programmed_picture_choices(stream):
    by_slot = defaultdict(set)
    for op, name, params in _commands(stream):
        if op == 11110 and len(params) == 14 and params[0] > 0 and name:
            if params[1] == 1:
                by_slot[params].add(name)
            elif params[1] == 0:
                # Fixed name-entry cells vary in position. The last parameter
                # can differ between choices at the very same position.
                by_slot[params[:-1]].add(name)
    return by_slot


def programmed_single_cell_banks(path, *, padded=False):
    """Require many identical alternatives repeated across independent picture slots."""
    try:
        if path.stat().st_size > 16 * 1024 * 1024:
            return set()
        cohorts = defaultdict(set)
        fixed = defaultdict(set)
        for event, script in _common_scripts(path.read_bytes()):
            for params, names in _programmed_picture_choices(script).items():
                if len(names) < 48:
                    continue
                if params[1] == 0:
                    fixed[params[4:], frozenset(names)].add((event, params[0], params[2:4]))
                else:
                    cohorts[params[1:], frozenset(names)].add((event, params[0]))
    except (EOFError, OSError, ValueError, OverflowError):
        return set()
    if padded:
        return _padded_bank_members(cohorts)
    for (style, names), positions in fixed.items():
        if len({xy for _, _, xy in positions}) >= 4:
            cohorts[style, names].update((ev, slot) for ev, slot, _ in positions)
    return set().union(*(names for (_, names), where in cohorts.items()
                         if len({event for event, _ in where}) >= 4
                         and len({slot for _, slot in where}) >= 4))


def _padded_bank_members(cohorts):
    """A padded glyph may occur in slightly different slot-specific repertoires."""
    groups = defaultdict(list)
    for (placement, names), where in cohorts.items():
        groups[placement].append((names, where))
    proved = set()
    for alternatives in groups.values():
        if not 1 <= len(alternatives) <= 256:
            continue
        for reference, _ in alternatives:
            witnesses = [(names, where) for names, where in alternatives
                         if 5 * len(names & reference) >= 4 * len(names | reference)]
            if (len({event for _, where in witnesses for event, _ in where}) < 8
                    or len({slot for _, where in witnesses for _, slot in where}) < 8):
                continue
            slots = defaultdict(set)
            for names, where in witnesses:
                these_slots = {slot for _, slot in where}
                for name in names:
                    slots[name].update(these_slots)
            proved.update(name for name, owned in slots.items() if len(owned) >= 8)
    return proved



def _map_pages(data):
    stream = BytesIO(data)
    if _ber(stream) != 10 or stream.read(10) != b"LcfMapUnit":
        return
    for tag, payload in _chunks(stream):
        if tag != 0x51:
            continue
        events = BytesIO(payload)
        for _ in range(_ber(events)):
            _ber(events)
            for tag, payload in _chunks(events):
                if tag != 5:
                    continue
                pages = BytesIO(payload)
                for _ in range(_ber(pages)):
                    _ber(pages)
                    for tag, payload in _chunks(pages):
                        if tag == 0x34 and payload:
                            yield BytesIO(payload)


def _wrapped_picture_rows(commands):
    """Identify classic picture banks positioned with two wrapped, row-indexed slots."""
    pictures = defaultdict(set)
    moves = defaultdict(set)
    multipliers = set()
    offsets = defaultdict(set)
    for op, name, p in commands:
        if op == 11110 and len(p) == 14 and p[1] == 0 and p[5] == 100 and name:
            pictures[name].add((p[0], p[2], p[3]))
        elif op == 11120 and len(p) == 16 and p[1] == 1 and p[5] == 100:
            moves[p[0]].add((p[2], p[3]))
        elif op == 10220 and len(p) == 7 and p[4] == 0:
            if p[0] == 1 and p[2] == p[1]+1 and p[3] == 3 and p[5] == 16:
                multipliers.add((p[1],p[2]))
            elif p[0] == 0 and p[1] == p[2] and p[3] == 1:
                offsets[p[1]].add(p[5])

    def signed(v):
        return v if v < (1 << 31) else v-(1 << 32)

    for name, poses in pictures.items():
        for slot,x,y in poses:
            for other,u,z in poses:
                span = signed(y)-signed(z)
                if slot == other or x != u or span < 128 or span % 16:
                    continue
                shared = moves[slot] & moves[other]
                for a,b in multipliers:
                    if not ((y in offsets[a] and z in offsets[b])
                            or (z in offsets[a] and y in offsets[b])):
                        continue
                    if any(var == a and (col,b) in shared for col,var in shared):
                        yield name, span, 16


def programmed_vertical_picture_banks(game):
    """Find full-height wrapped banks without reading or executing game binaries."""
    found = defaultdict(set)
    spent = 0
    for file in sorted(game.glob("*.lmu")):
        try:
            size = file.stat().st_size
            if size > 8*1024*1024 or spent + size > 32*1024*1024:
                continue
            spent += size
            for page in _map_pages(file.read_bytes()):
                for name, height, pitch in _wrapped_picture_rows(_commands(page)):
                    found[name].add((height,pitch))
        except (EOFError, OSError, ValueError, OverflowError):
            continue
    return {name: next(iter(matches)) for name,matches in found.items() if len(matches) == 1}
