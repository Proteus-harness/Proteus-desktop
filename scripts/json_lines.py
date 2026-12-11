"""LF framing shared by build and release verification subprocesses."""


def output_lines(output):
    """Yield LF-framed process records, without splitting Unicode JSON strings."""
    start = 0
    while (end := output.find("\n", start)) != -1:
        line_end = end - 1 if end > start and output[end - 1] == "\r" else end
        yield output[start:line_end]
        start = end + 1
    if start < len(output):
        yield output[start:]
