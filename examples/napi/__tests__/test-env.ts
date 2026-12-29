// The Emscripten lanes set WASI_TEST too. wasm32-unknown-emscripten has no
// threads (an AsyncTask runs on the JS thread), and a built-in Tokio `async fn`
// rejects there without the hosted event loop.
export const isEmscripten = Boolean(process.env.EMSCRIPTEN_TEST)
export const noTokioAsync = isEmscripten && !process.env.EMSCRIPTEN_HOSTED_TOKIO
