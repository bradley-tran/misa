# softfloat-pure

The arithmetic core and license files here come from
[softfloat-pure 0.3.4](https://github.com/HarryR/softfloat-pure/tree/f655f4c3119f6e8b05cf4790df705c6e54520611)
at commit `f655f4c3119f6e8b05cf4790df705c6e54520611`.
The runtime compiles `src/softfloat/mod.rs` directly with its RISC-V
specialization. The upstream Rust wrapper, command-line tools and their
dependencies are omitted.

Local correction in `f64_classify.rs` uses the full 11-bit exponent
(`0x7ff`) to recognize binary64 infinities and NaNs. The upstream comparison
against `0xff` also misclassifies some normal values.

Keep the upstream notices, including [LICENSE-SoftFloat](LICENSE-SoftFloat),
with source and binary distributions. See also [LICENSE-MIT](LICENSE-MIT)
and [LICENSE-APACHE](LICENSE-APACHE).
