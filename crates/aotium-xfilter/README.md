# aotium-xfilter

Policy-enforcing X11 filtering proxy for Aotium's Minecraft launcher on Linux.

**Source and reference implementation:** this crate is a Rust port of
[`a-d-j-i/x11_filter`](https://github.com/a-d-j-i/x11_filter) by Andres
Adjimann (MIT License, Copyright (c) 2026 Andres Adjimann). The original's
two Python files map onto the Rust modules as follows:

| Upstream file | This crate |
|---|---|
| `xfilter_core.py` (relay) | `wire`, `xauth`, `protocol`, `socket`, `relay`, `profile` |
| `xfilter.py` (policy) | `policy`, `judge`, `reply`, `learn`, `server`, `main` |

The Minecraft fork policy (render path open, capture path closed) and the
behaviour of the original's security audit are carried over; see the module
docs for the details and the reasons behind each rule.

## License

Upstream `x11_filter` is MIT-licensed:

```
MIT License

Copyright (c) 2026 Andres Adjimann <aadjiman@gmail.com>

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```

As part of Aotium Desktop, this crate is distributed under
GPL-3.0-or-later; see the repository root `LICENSE` and `NOTICE`.
