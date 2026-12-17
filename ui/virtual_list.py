"""Shared scheduling and overscan for Tk lists."""


class FrameUpdate:
    """Keep one pending redraw, always reading the latest viewport."""

    def __init__(self, widget, draw):
        self.widget = widget
        self.draw = draw
        self.job = None
        widget.bind("<Destroy>", self.cancel, add="+")

    def cancel(self, event=None):
        if self.job is not None:
            self.widget.after_cancel(self.job)
            self.job = None

    def request(self, event=None):
        if self.job is None:
            self.job = self.widget.after(16, self.flush)

    def flush(self):
        self.job = None
        self.draw()

    def connect(self, scrollbar):
        def scroll(first, last):
            scrollbar.set(first, last)
            self.request()

        self.widget.configure(yscrollcommand=scroll)
        self.widget.bind("<Configure>", self.request, add="+")


def viewport(canvas):
    top = canvas.canvasy(0)
    height = canvas.winfo_height()
    return max(0, top - height // 2), top + height + height // 2


class RowHeights:
    """Fenwick tree for pixel offsets and variable-height row lookup."""

    def __init__(self, heights):
        self.heights = heights
        self.total = sum(heights)
        self.sums = [0, *heights]
        for i in range(1, len(self.sums)):
            parent = i + (i & -i)
            if parent < len(self.sums):
                self.sums[parent] += self.sums[i]

    def resize(self, index, height):
        delta = height - self.heights[index]
        self.heights[index] = height
        self.total += delta
        i = index + 1
        while i < len(self.sums):
            self.sums[i] += delta
            i += i & -i

    def top(self, index):
        offset = 0
        while index:
            offset += self.sums[index]
            index -= index & -index
        return offset

    def row_at(self, y):
        # Find the number of complete rows above y, including the end sentinel.
        index = 0
        step = 1 << (len(self.sums).bit_length() - 1)
        while step:
            candidate = index + step
            if candidate < len(self.sums) and self.sums[candidate] <= y:
                y -= self.sums[candidate]
                index = candidate
            step >>= 1
        return index

    def visible(self, canvas):
        top, bottom = viewport(canvas)
        return range(self.row_at(top), min(len(self.heights), self.row_at(bottom) + 1))
