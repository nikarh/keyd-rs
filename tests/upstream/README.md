keyd's own tests of its keyboard logic (`t/*.t` and `t/test.conf` of keyd 2.6.0, MIT, see LICENSE-keyd), run by
`tests/upstream.rs` exactly as keyd's `test-io` runs them: one keyboard for all files, in byte order, each file's
time starting at 0. Each file lists input events, a blank line, then the expected output.
