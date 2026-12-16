// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================
// qubit-style: allow coverage-cfg

#[cfg(coverage)]
use std::cell::Cell;
use std::io;

use qubit_codec::AsyncTranscodeDecodeInput;
use qubit_codec::AsyncTranscodeDecodeStep;
use qubit_codec::TranscodeStatus;
use qubit_codec::Transcoder;
use qubit_codec_text::CharsetCodec;
use qubit_codec_text::CharsetDecodePolicy;
use qubit_codec_text::CharsetDecoder;
use qubit_io::AsyncByteInput;

use crate::AsyncTextLineReader;
use crate::AsyncTextReader;
use crate::TextReaderParts;
use crate::io_error::capacity_error_to_io;
use crate::io_error::decode_error_to_io;
use crate::line_ending_set::LineEndingSet;
use crate::line_ending_set::append_limited_char;
use crate::line_ending_set::ends_after_cr;
use crate::line_ending_set::ends_without_lookahead;
use crate::line_ending_set::needs_crlf_lookahead;

/// Default encoded-byte capacity used by asynchronous charset readers.
const DEFAULT_BUFFER_CAPACITY: usize = 8 * 1024;

/// Minimum capacity needed to preserve built-in Unicode codec tails.
const MIN_TEXT_BUFFER_CAPACITY: usize = 4;

/// Asynchronously decodes a byte input with a charset codec.
///
/// The codec itself remains synchronous, deterministic state. Only fetching
/// more encoded bytes is asynchronous. Bytes already obtained from the input
/// are committed to this reader before another suspension point, so cancelling
/// a read future does not discard a partially received encoded character.
/// Buffered decoding may inspect bytes beyond the requested character or line.
/// Under a reporting policy, malformed data later in the same decoding window
/// may cause an error before an earlier valid character or complete line is
/// returned. How much text has been delivered when an error occurs can depend
/// on input chunking. An error does not guarantee delivery of every valid
/// prefix, input rollback, or a generally safe retry; decoded characters not
/// registered as readable are distinct from text already appended to the
/// caller's output.
///
/// # Type Parameters
///
/// - `I`: Asynchronous byte input decoded by this reader.
/// - `C`: Charset codec that converts encoded bytes into Unicode characters.
///
/// # Examples
///
/// ```no_run
/// use qubit_codec_text::{CharsetDecodePolicy, Utf8Codec};
/// use qubit_io::AsyncByteInput;
/// use qubit_io_text::AsyncCharsetTextReader;
///
/// async fn read_all<I>(input: I) -> std::io::Result<String>
/// where
///     I: AsyncByteInput + Unpin,
/// {
///     let mut reader = AsyncCharsetTextReader::new(
///         input,
///         Utf8Codec,
///         CharsetDecodePolicy::report(),
///     );
///     let mut text = String::new();
///     reader.read_to_string_async(&mut text).await?;
///     Ok(text)
/// }
/// ```
#[derive(Debug)]
pub struct AsyncCharsetTextReader<I, C>
where
    I: AsyncByteInput,
    C: CharsetCodec<Unit = u8>,
{
    /// Retains encoded bytes fetched ahead of the logical text position.
    input: AsyncTranscodeDecodeInput<I>,
    /// Retains charset decoder state across encoded input boundaries.
    decoder: CharsetDecoder<C>,
    /// Decoded storage whose unread window is `char_position..char_limit`.
    chars: Vec<char>,
    /// Start of the unread decoded window, never greater than `char_limit`.
    char_position: usize,
    /// End of the unread decoded window, never greater than `chars.len()`.
    char_limit: usize,
    /// Terminators recognized by new line reads; rejected-line recovery keeps
    /// the policy snapshot stored in `rejected_line`.
    line_endings: LineEndingSet,
    /// Character logically preceding the unread decoded window, retained by
    /// line-ending lookahead or append-limit handling.
    pending_char: Option<char>,
    /// Retains the original append limit and line-ending policy while an
    /// oversized line is being discarded across suspension or input errors.
    rejected_line: Option<(usize, LineEndingSet)>,
    /// Records successful decoder reset, without promising rollback on error.
    started: bool,
    /// Records that EOF decoding has started, even when it yielded characters.
    eof_started: bool,
    /// Records that EOF decoding completed before its characters were
    /// delivered.
    eof_complete: bool,
    /// Records successful decoder finalization; finalization output or a
    /// retained character may still await delivery to the caller.
    finished: bool,
}

impl<I, C> AsyncCharsetTextReader<I, C>
where
    I: AsyncByteInput,
    C: CharsetCodec<Unit = u8>,
{
    /// Creates an asynchronous charset reader with the default buffer size.
    ///
    /// # Parameters
    ///
    /// - `input`: Asynchronous encoded-byte input.
    /// - `codec`: Charset codec used to decode the input.
    /// - `policy`: Malformed and incomplete input policy.
    ///
    /// # Returns
    ///
    /// Returns a reader whose construction performs no input operation.
    #[must_use]
    #[inline]
    pub fn new(input: I, codec: C, policy: CharsetDecodePolicy) -> Self {
        Self::new_with_buffer_capacity(input, codec, policy, DEFAULT_BUFFER_CAPACITY)
    }

    /// Creates an asynchronous charset reader with a requested buffer size.
    ///
    /// # Parameters
    ///
    /// - `input`: Asynchronous encoded-byte input.
    /// - `codec`: Charset codec used to decode the input.
    /// - `policy`: Malformed and incomplete input policy.
    /// - `buffer_capacity`: Requested internal byte capacity.
    ///
    /// # Returns
    ///
    /// Returns a reader whose byte buffer is large enough to retain built-in
    /// Unicode codec tails.
    ///
    /// # Panics
    ///
    /// Panics if `buffer_capacity` exceeds the maximum supported allocation
    /// size.
    #[must_use]
    pub fn new_with_buffer_capacity(input: I, codec: C, policy: CharsetDecodePolicy, buffer_capacity: usize) -> Self {
        let capacity = buffer_capacity.max(MIN_TEXT_BUFFER_CAPACITY);
        let decoder = CharsetDecoder::with_policy(codec, policy);
        Self {
            input: AsyncTranscodeDecodeInput::with_capacity(input, capacity),
            decoder,
            chars: vec!['\0'; capacity],
            char_position: 0,
            char_limit: 0,
            line_endings: LineEndingSet::ALL,
            pending_char: None,
            rejected_line: None,
            started: false,
            eof_started: false,
            eof_complete: false,
            finished: false,
        }
    }

    /// Returns a shared reference to the asynchronous byte input.
    ///
    /// # Returns
    ///
    /// Returns the wrapped input. It may be positioned beyond encoded bytes
    /// retained by this reader.
    #[must_use = "inspect the wrapped input's logical position before continuing"]
    #[inline]
    pub const fn input(&self) -> &I {
        self.input.inner()
    }

    /// Returns the line endings recognized by this reader.
    #[must_use]
    #[inline]
    pub const fn line_endings(&self) -> LineEndingSet {
        self.line_endings
    }

    /// Returns a mutable reference to the asynchronous byte input.
    ///
    /// Mutating the input directly can invalidate the logical stream position
    /// represented by retained bytes.
    ///
    /// # Returns
    ///
    /// Returns the wrapped input.
    #[must_use = "use the mutable input reference without invalidating retained bytes"]
    #[inline]
    pub fn input_mut(&mut self) -> &mut I {
        self.input.inner_mut()
    }

    /// Sets the line endings recognized by asynchronous line reads.
    ///
    /// # Parameters
    /// - `line_endings`: Accepted line-ending sequences.
    ///
    /// # Returns
    /// This reader with the requested line-ending configuration.
    #[must_use]
    #[inline]
    pub const fn with_line_endings(mut self, line_endings: LineEndingSet) -> Self {
        self.line_endings = line_endings;
        self
    }

    /// Forces one EOF status for coverage-only branch tests.
    ///
    /// # Parameters
    ///
    /// - `mode`: Coverage override selector; zero leaves the decoder status
    ///   unchanged.
    #[doc(hidden)]
    #[cfg(coverage)]
    pub fn coverage_force_next_eof_status(mode: u8) {
        COVERAGE_FORCE_EOF_STATUS.with(|state| state.set(mode));
    }

    /// Consumes this reader and returns every component that may contain
    /// unread logical input.
    ///
    /// The returned characters must be processed before continuing the text
    /// stream. The returned byte buffer must be consumed before reading from
    /// the wrapped input because the wrapped input can be physically ahead of
    /// that buffer. This method does not finish the decoder.
    ///
    /// # Returns
    ///
    /// Returns named components for the input, unread encoded bytes, decoder,
    /// and decoded characters not yet returned by this reader.
    pub fn into_parts(self) -> TextReaderParts<I, CharsetDecoder<C>> {
        let (input, unread) = self.input.into_parts();
        let mut pending_chars = Vec::new();
        if let Some(ch) = self.pending_char {
            pending_chars.push(ch);
        }
        pending_chars.extend_from_slice(&self.chars[self.char_position..self.char_limit]);
        TextReaderParts {
            input,
            unread_bytes: unread,
            decoder: self.decoder,
            pending_chars,
        }
    }

    /// Returns whether at least one decoded character is buffered.
    #[must_use]
    #[inline]
    fn has_buffered_chars(&self) -> bool {
        self.char_position < self.char_limit
    }

    /// Clears the decoded-character window.
    #[inline]
    fn clear_chars(&mut self) {
        self.char_position = 0;
        self.char_limit = 0;
    }

    /// Starts the decoder lifecycle before the first input operation.
    ///
    /// # Panics
    ///
    /// Panics if the decoder writes more characters than its reported reset
    /// bound.
    ///
    /// # Errors
    ///
    /// Returns capacity or decoder reset errors.
    fn ensure_started(&mut self) -> io::Result<()> {
        if self.started {
            return Ok(());
        }
        let required = self.decoder.max_reset_output_len().map_err(capacity_error_to_io)?;
        if self.chars.len() < required {
            self.chars.resize(required, '\0');
        }
        let written = self
            .decoder
            .reset(self.chars.as_mut_slice(), 0)
            .map_err(decode_error_to_io)?;
        assert!(written <= required, "decoder reset exceeded its bound");
        self.started = true;
        self.char_position = 0;
        self.char_limit = written;
        Ok(())
    }

    /// Finishes decoder-owned output after all encoded input is consumed.
    ///
    /// # Panics
    ///
    /// Panics if the decoder writes more characters than its reported finish
    /// bound.
    ///
    /// # Errors
    ///
    /// Returns capacity or decoder finalization errors.
    fn finish_decoder(&mut self) -> io::Result<bool> {
        if self.finished {
            return Ok(false);
        }
        let required = self.decoder.max_finish_output_len().map_err(capacity_error_to_io)?;
        if self.chars.len() < required {
            self.chars.resize(required, '\0');
        }
        let written = self
            .decoder
            .finish(self.chars.as_mut_slice(), 0)
            .map_err(decode_error_to_io)?;
        assert!(written <= required, "decoder finish exceeded its bound");
        self.finished = true;
        self.char_position = 0;
        self.char_limit = written;
        Ok(written > 0)
    }

    /// Decodes retained EOF input according to the decoder's policy.
    ///
    /// # Returns
    ///
    /// Returns whether finalization made a decoded character available.
    ///
    /// # Errors
    ///
    /// Returns EOF decoding or decoder finalization errors.
    fn decode_eof(&mut self) -> io::Result<bool>
    where
        I: Unpin,
    {
        self.eof_started = true;
        let char_capacity = self.chars.len();
        let progress = self.input.transcode_eof_step(
            &mut self.decoder,
            &mut decode_error_to_io,
            self.chars.as_mut_slice(),
            0,
            char_capacity,
        )?;
        self.char_position = 0;
        self.char_limit = progress.written();
        let status = coverage_eof_status(progress.status());
        if matches!(status, TranscodeStatus::Complete) {
            self.eof_complete = true;
        }
        if self.has_buffered_chars() {
            return Ok(true);
        }
        match status {
            TranscodeStatus::NeedOutput { required, .. } => {
                self.chars.resize(required.get(), '\0');
                self.decode_eof()
            }
            TranscodeStatus::Complete => self.finish_decoder(),
            TranscodeStatus::NeedInput { .. } => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "decoder requested more input after EOF",
            )),
        }
    }

    /// Decodes enough retained input to make one character available.
    ///
    /// # Errors
    ///
    /// Returns input, decoding, or incomplete-EOF errors.
    async fn fill_chars_async(&mut self) -> io::Result<bool>
    where
        I: Unpin,
    {
        if self.has_buffered_chars() {
            return Ok(true);
        }
        if self.finished {
            return Ok(false);
        }
        self.ensure_started()?;
        if self.has_buffered_chars() {
            return Ok(true);
        }
        if self.eof_complete {
            return self.finish_decoder();
        }
        if self.eof_started {
            return self.decode_eof();
        }
        loop {
            self.clear_chars();
            let char_capacity = self.chars.len();
            match self
                .input
                .transcode_async(
                    &mut self.decoder,
                    &mut decode_error_to_io,
                    self.chars.as_mut_slice(),
                    0,
                    char_capacity,
                )
                .await?
            {
                AsyncTranscodeDecodeStep::EndOfInput => {
                    return self.decode_eof();
                }
                AsyncTranscodeDecodeStep::Progress(progress) => {
                    self.char_position = 0;
                    self.char_limit = progress.written();
                    if self.has_buffered_chars() {
                        return Ok(true);
                    }
                    match progress.status() {
                        TranscodeStatus::Complete => continue,
                        TranscodeStatus::NeedInput { required, .. } => {
                            if !self.input.fill_until_async(required.get()).await? {
                                return self.decode_eof();
                            }
                        }
                        TranscodeStatus::NeedOutput { required, .. } => {
                            if self.chars.len() < required.get() {
                                self.chars.resize(required.get(), '\0');
                            }
                        }
                    }
                }
            }
        }
    }
}

impl<I, C> AsyncTextReader for AsyncCharsetTextReader<I, C>
where
    I: AsyncByteInput + Unpin,
    C: CharsetCodec<Unit = u8>,
{
    /// Uses `io::Error` for failures produced while reading and decoding text.
    type Error = io::Error;

    /// Reads the next decoded character through the asynchronous text-reader
    /// contract.
    ///
    /// # Returns
    ///
    /// The next decoded character, or `None` when decoding reaches EOF.
    ///
    /// # Errors
    ///
    /// Returns input or decoding errors.
    #[inline]
    async fn read_char_async(&mut self) -> Result<Option<char>, Self::Error> {
        AsyncCharsetTextReader::read_char_async(self).await
    }

    /// Appends up to `max` decoded characters through the asynchronous
    /// text-reader contract.
    ///
    /// # Parameters
    ///
    /// - `output`: Destination character vector.
    /// - `max`: Maximum number of characters to append.
    ///
    /// # Returns
    ///
    /// The number of appended characters.
    ///
    /// # Errors
    ///
    /// Returns input or decoding errors.
    #[inline]
    async fn read_chars_async(&mut self, output: &mut Vec<char>, max: usize) -> Result<usize, Self::Error> {
        AsyncCharsetTextReader::read_chars_async(self, output, max).await
    }

    /// Appends all remaining decoded text through the asynchronous text-reader
    /// contract.
    ///
    /// # Parameters
    ///
    /// - `output`: Destination string.
    ///
    /// # Returns
    ///
    /// The number of appended Unicode scalar values.
    ///
    /// # Errors
    ///
    /// Returns input or decoding errors.
    #[inline]
    async fn read_to_string_async(&mut self, output: &mut String) -> Result<usize, Self::Error> {
        AsyncCharsetTextReader::read_to_string_async(self, output).await
    }
}

impl<I, C> AsyncTextLineReader for AsyncCharsetTextReader<I, C>
where
    I: AsyncByteInput + Unpin,
    C: CharsetCodec<Unit = u8>,
{
    /// Appends one decoded line through the asynchronous text-line-reader
    /// contract.
    ///
    /// # Parameters
    ///
    /// - `output`: Destination string.
    ///
    /// # Returns
    ///
    /// Whether a line or final unterminated line was read.
    ///
    /// # Errors
    ///
    /// Returns input or decoding errors.
    #[inline]
    async fn read_line_async(&mut self, output: &mut String) -> Result<bool, Self::Error> {
        AsyncCharsetTextReader::read_line_async(self, output).await
    }
}

#[cfg(coverage)]
thread_local! {
    static COVERAGE_FORCE_EOF_STATUS: Cell<u8> = const { Cell::new(0) };
}

/// Applies a one-shot coverage override to the EOF transcode status.
///
/// # Parameters
///
/// - `status`: Decoder status to retain unless a coverage override is pending.
///
/// # Returns
///
/// Returns the pending override once, or `status` when none is pending.
#[cfg(coverage)]
fn coverage_eof_status(status: TranscodeStatus) -> TranscodeStatus {
    match COVERAGE_FORCE_EOF_STATUS.with(|state| state.replace(0)) {
        1 => TranscodeStatus::NeedInput {
            required: std::num::NonZeroUsize::MIN,
        },
        2 => TranscodeStatus::NeedOutput {
            required: std::num::NonZeroUsize::MIN,
        },
        _ => status,
    }
}

/// Returns the EOF transcode status unchanged outside coverage builds.
///
/// # Parameters
///
/// - `status`: Decoder status produced at EOF.
///
/// # Returns
///
/// Returns `status` unchanged.
#[cfg(not(coverage))]
fn coverage_eof_status(status: TranscodeStatus) -> TranscodeStatus {
    status
}

impl<I, C> AsyncCharsetTextReader<I, C>
where
    I: AsyncByteInput + Unpin,
    C: CharsetCodec<Unit = u8>,
{
    /// Asynchronously reads the next decoded character.
    ///
    /// # Returns
    ///
    /// Returns `Some(character)` when one is available, or `None` at EOF.
    ///
    /// # Errors
    ///
    /// Returns input, decoder, or incomplete-EOF errors. Returns
    /// [`io::ErrorKind::InvalidInput`] without consuming input while discard
    /// of a rejected line is interrupted; resume with a line-reading method.
    ///
    /// # Cancellation safety
    ///
    /// Cancelling this future retains fetched bytes and decoder state in this
    /// reader. Retrying on the same reader does not discard a partial encoded
    /// character.
    pub async fn read_char_async(&mut self) -> io::Result<Option<char>> {
        self.ensure_not_rejecting_line_async()?;
        self.read_char_actual_async().await
    }

    /// Reads a decoded character without checking rejected-line state.
    async fn read_char_actual_async(&mut self) -> io::Result<Option<char>> {
        if let Some(ch) = self.pending_char.take() {
            return Ok(Some(ch));
        }
        if !self.fill_chars_async().await? {
            return Ok(None);
        }
        let ch = self.chars[self.char_position];
        self.char_position += 1;
        Ok(Some(ch))
    }

    /// Asynchronously appends up to `max` decoded characters.
    ///
    /// # Parameters
    ///
    /// - `output`: Destination character vector.
    /// - `max`: Maximum number of characters to append.
    ///
    /// # Returns
    ///
    /// Returns the number of appended characters.
    ///
    /// # Errors
    ///
    /// Returns input and decoding errors. Returns
    /// [`io::ErrorKind::InvalidInput`] without consuming input while discard
    /// of a rejected line is interrupted; resume with a line-reading method.
    ///
    /// # Cancellation safety
    ///
    /// Cancelling this future retains reader state, but `output` can already
    /// contain a successfully decoded prefix. Resume on the same reader and
    /// do not append that prefix a second time.
    pub async fn read_chars_async(&mut self, output: &mut Vec<char>, max: usize) -> io::Result<usize> {
        if max == 0 {
            return Ok(0);
        }
        self.ensure_not_rejecting_line_async()?;
        let mut count = 0;
        if max > 0
            && let Some(ch) = self.pending_char.take()
        {
            output.push(ch);
            count = 1;
        }
        while count < max && self.fill_chars_async().await? {
            let available = self.char_limit - self.char_position;
            let take = available.min(max - count);
            let end = self.char_position + take;
            output.extend_from_slice(&self.chars[self.char_position..end]);
            self.char_position = end;
            count += take;
        }
        Ok(count)
    }

    /// Asynchronously appends all remaining decoded text to a string.
    ///
    /// # Parameters
    ///
    /// - `output`: Destination string.
    ///
    /// # Returns
    ///
    /// Returns the number of appended Unicode scalar values.
    ///
    /// # Errors
    ///
    /// Returns input and decoding errors. Returns
    /// [`io::ErrorKind::InvalidInput`] without consuming input while discard
    /// of a rejected line is interrupted; resume with a line-reading method.
    ///
    /// # Cancellation safety
    ///
    /// Cancelling this future retains reader state, but `output` can already
    /// contain a successfully decoded prefix. Resume on the same reader and
    /// do not append that prefix a second time.
    pub async fn read_to_string_async(&mut self, output: &mut String) -> io::Result<usize> {
        self.ensure_not_rejecting_line_async()?;
        let mut count = 0;
        if let Some(ch) = self.pending_char.take() {
            output.push(ch);
            count = 1;
        }
        while self.fill_chars_async().await? {
            let chars = &self.chars[self.char_position..self.char_limit];
            output.extend(chars.iter());
            count += chars.len();
            self.char_position = self.char_limit;
        }
        Ok(count)
    }

    /// Asynchronously appends decoded text while enforcing a UTF-8 byte limit.
    ///
    /// # Parameters
    ///
    /// - `output`: Destination string to append to.
    /// - `max_append_len`: Maximum UTF-8 byte length appended by this call.
    ///
    /// # Returns
    ///
    /// Returns the number of Unicode scalar values appended to `output`.
    /// The limit applies to this invocation only; a prefix retained after a
    /// cancelled call is not charged against a later call's limit. For an
    /// aggregate message budget, retain the output byte length at the start
    /// of the message as `message_start`. Compute the message's used bytes
    /// with `output.len().checked_sub(message_start)`, then compute the
    /// remaining budget with `total_limit.checked_sub(used)`. Handle either
    /// failed subtraction before calling this method. Existing output
    /// before `message_start` is not charged to the message budget.
    ///
    /// See the [cumulative text budget guide](https://github.com/qubit-ltd/rs-io-text/blob/main/doc/user_guide.md#cumulative-text-budget)
    /// for a complete example.
    ///
    /// # Errors
    ///
    /// Returns input and decoding errors. Returns
    /// [`io::ErrorKind::InvalidData`] and restores `output` to its original
    /// length when the next decoded character would exceed
    /// `max_append_len`. Previously consumed characters remain consumed by
    /// the reader.
    ///
    /// # Cancellation safety
    ///
    /// Cancelling this future retains reader state, but `output` can already
    /// contain a successfully decoded prefix. Resume on the same reader and
    /// do not append that prefix a second time. A later call starts a fresh
    /// append limit, and an overflow rolls back only text appended by that
    /// later call; it does not roll back reader input already consumed.
    /// While discarding a rejected line is interrupted, this method returns
    /// [`io::ErrorKind::InvalidInput`] without consuming input; resume with a
    /// line-reading method.
    pub async fn read_to_string_limited_async(
        &mut self,
        output: &mut String,
        max_append_len: usize,
    ) -> io::Result<usize> {
        self.ensure_not_rejecting_line_async()?;
        let initial_len = output.len();
        let mut count = 0;
        while let Some(ch) = self.read_char_async().await? {
            if let Err(error) = append_limited_char(output, initial_len, max_append_len, ch) {
                self.pending_char = Some(ch);
                return Err(error);
            }
            count += 1;
        }
        Ok(count)
    }

    /// Asynchronously appends one line, including a trailing newline.
    ///
    /// # Parameters
    ///
    /// - `output`: Destination string.
    ///
    /// # Returns
    ///
    /// Returns `true` when this call appended at least one character, or
    /// `false` when this call reached EOF without appending. After a cancelled
    /// call or an input error that the caller has determined is recoverable,
    /// `false` can coexist with a prefix retained in `output`; deliver that
    /// current line once before clearing `output`.
    ///
    /// # Errors
    ///
    /// Returns input and decoding errors. If a previous limited read rejected
    /// a line, this call first completes discarding that line and returns its
    /// original [`io::ErrorKind::InvalidData`] error.
    ///
    /// # Cancellation safety
    ///
    /// Cancelling this future retains reader state, but `output` can already
    /// contain a successfully decoded line prefix. Resume on the same reader
    /// and do not append that prefix a second time.
    /// A resumed call returning `false` only means it appended no characters
    /// before reaching EOF; it does not mean `output` is empty. Deliver any
    /// retained current-line prefix once. Propagate input or decoding errors
    /// unless the caller independently knows that continuing is safe; this
    /// method does not retry errors.
    ///
    /// If the line has already exceeded its limit, resume with a line-reading
    /// method on the same reader. The reader completes discarding the rejected
    /// record with the original limit and line-ending policy before reporting
    /// `InvalidData`. Character reads and `into_parts` do not resume this line
    /// recovery.
    #[inline]
    pub async fn read_line_async(&mut self, output: &mut String) -> io::Result<bool> {
        self.read_line_async_impl(output, None).await
    }

    /// Asynchronously appends one decoded line while enforcing a UTF-8 byte
    /// limit.
    ///
    /// # Parameters
    ///
    /// - `output`: Destination string. The line is appended to existing
    ///   content.
    /// - `max_append_len`: Maximum UTF-8 byte length appended by this call.
    ///
    /// # Returns
    ///
    /// Returns `true` when a line or final unterminated line was read, or
    /// `false` at EOF when this call appended no text. After a cancelled call
    /// or an input error that the caller has determined is recoverable,
    /// `false` can coexist with a prefix retained in `output`; deliver that
    /// current line once before clearing `output`.
    ///
    /// # Errors
    ///
    /// Returns input or decoding errors, or [`io::ErrorKind::InvalidData`]
    /// when the decoded line exceeds `max_append_len`. On overflow, `output`
    /// is restored to its original length and the oversized line is discarded
    /// through its configured line ending before `InvalidData` is returned.
    /// If cancellation or an input error interrupts that discard, the next
    /// line-read call on this reader resumes it and reports `InvalidData` only
    /// after reaching the saved line boundary. An input error encountered
    /// during recovery is returned first.
    ///
    /// # Cancellation safety
    ///
    /// Cancelling before overflow retains reader state, but `output` can
    /// already contain a successfully decoded prefix. Resume on the same
    /// reader and do not append that prefix a second time; the byte limit is
    /// per call. After overflow, a cancelled discard or an input error leaves
    /// the rejected record pending. A later line-read call on this reader
    /// continues discarding it with the original limit and line-ending
    /// policy, then reports `InvalidData` once. That recovery call does not
    /// change its output. A later line-read call can then read the next record.
    /// Character reads and `into_parts` do not resume rejected-line recovery.
    /// If a resumed call reaches EOF and returns `false`, `output` can still
    /// contain the retained prefix; deliver it once. For a rejected line,
    /// continue using a line-read method on the same reader to finish its
    /// discard; the unlimited-line recovery example does not cover that case.
    #[inline]
    pub async fn read_line_limited_async(&mut self, output: &mut String, max_append_len: usize) -> io::Result<bool> {
        self.read_line_async_impl(output, Some(max_append_len)).await
    }
    /// Reads one line with an optional UTF-8 append limit.
    ///
    /// # Parameters
    ///
    /// - `output`: Destination string to which the line is appended.
    /// - `max_append_len`: Optional maximum UTF-8 byte length appended by this
    ///   call.
    ///
    /// # Returns
    ///
    /// Returns whether a line or final unterminated line was read.
    ///
    /// # Errors
    ///
    /// Returns input or decoding errors, or `InvalidData` after rejecting an
    /// oversized line.
    async fn read_line_async_impl(&mut self, output: &mut String, max_append_len: Option<usize>) -> io::Result<bool> {
        if self.rejected_line.is_some() {
            return Err(self.finish_rejected_line_async().await?);
        }
        let initial_len = output.len();
        let mut read = false;
        while let Some(ch) = self.read_char_async().await? {
            read = true;
            if needs_crlf_lookahead(ch, self.line_endings) {
                if let Some(max_append_len) = max_append_len
                    && ch.len_utf8() > max_append_len.saturating_sub(output.len() - initial_len)
                {
                    output.truncate(initial_len);
                    self.pending_char = Some(ch);
                    self.rejected_line = Some((max_append_len, self.line_endings));
                    return Err(self.finish_rejected_line_async().await?);
                }

                // Keep CR pending while the CRLF lookahead may suspend. If
                // this future is cancelled, the next call can resume from CR.
                self.pending_char = Some('\r');
                let next = self.read_char_from_buffer_async().await?;
                self.pending_char = None;
                match next {
                    Some('\n') => {
                        // CR was checked before the await and output did not
                        // change during lookahead.
                        output.push('\r');
                        self.append_line_char(output, initial_len, max_append_len, '\n')?;
                        return Ok(true);
                    }
                    Some(next) => {
                        output.push('\r');
                        self.pending_char = Some(next);
                        if ends_after_cr(Some(next), self.line_endings) {
                            return Ok(true);
                        }
                        continue;
                    }
                    None => {
                        output.push('\r');
                        return Ok(ends_after_cr(None, self.line_endings));
                    }
                }
            }

            if let Err(error) = self.append_line_char(output, initial_len, max_append_len, ch) {
                self.pending_char = Some(ch);
                let Some(limit) = max_append_len else {
                    return Err(error);
                };
                self.rejected_line = Some((limit, self.line_endings));
                return Err(self.finish_rejected_line_async().await?);
            }
            if ends_without_lookahead(ch, self.line_endings) {
                return Ok(true);
            }
        }
        Ok(read)
    }

    /// Finishes discarding a previously rejected line before reporting its
    /// original append-limit error.
    ///
    /// The rejected line's original limit and line-ending policy remain in
    /// `rejected_line` while this future is pending or returns an input error.
    /// Cancelling this future therefore leaves the same line ready for another
    /// line-read attempt. The caller must have recorded a rejected line first.
    ///
    /// # Errors
    ///
    /// Returns an input or decoding error if discarding cannot continue yet.
    ///
    /// # Panics
    ///
    /// Panics if recovery is requested without a previously rejected line.
    async fn finish_rejected_line_async(&mut self) -> io::Result<io::Error> {
        let (limit, line_endings) = self
            .rejected_line
            .expect("a rejected line must exist before discard resumes");
        self.discard_line_after_limit_async(line_endings).await?;
        self.rejected_line = None;
        Ok(crate::io_error::text_append_limit_error(limit))
    }

    /// Reads one decoded character without consulting `pending_char`.
    ///
    /// # Errors
    ///
    /// Returns input, decoding, or incomplete-EOF errors.
    async fn read_char_from_buffer_async(&mut self) -> io::Result<Option<char>> {
        if !self.fill_chars_async().await? {
            return Ok(None);
        }
        let ch = self.chars[self.char_position];
        self.char_position += 1;
        Ok(Some(ch))
    }

    /// Rejects character reads while a rejected line awaits recovery.
    fn ensure_not_rejecting_line_async(&self) -> io::Result<()> {
        if self.rejected_line.is_some() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "resume the rejected line with a line-reading method",
            ));
        }
        Ok(())
    }

    /// Discards the remainder of the current line after a bounded read fails.
    ///
    /// # Parameters
    ///
    /// - `line_endings`: Terminators that end the rejected line.
    ///
    /// # Errors
    ///
    /// Returns input or decoding errors encountered while discarding.
    async fn discard_line_after_limit_async(&mut self, line_endings: LineEndingSet) -> io::Result<()> {
        loop {
            let Some(ch) = self.read_char_actual_async().await? else {
                return Ok(());
            };
            if needs_crlf_lookahead(ch, line_endings) {
                self.pending_char = Some('\r');
                let next = self.read_char_from_buffer_async().await?;
                self.pending_char = None;
                match next {
                    Some('\n') => return Ok(()),
                    Some(next) => {
                        self.pending_char = Some(next);
                        if ends_after_cr(Some(next), line_endings) {
                            return Ok(());
                        }
                        continue;
                    }
                    None => return Ok(()),
                }
            }
            if ends_without_lookahead(ch, line_endings) {
                return Ok(());
            }
        }
    }

    /// Appends one line character, enforcing the optional UTF-8 byte limit.
    ///
    /// # Parameters
    ///
    /// - `output`: Destination string receiving the character.
    /// - `initial_len`: Original output length used to measure appended bytes.
    /// - `max_append_len`: Optional maximum number of appended UTF-8 bytes.
    /// - `ch`: Character to append.
    ///
    /// # Errors
    ///
    /// Returns `InvalidData` if appending `ch` would exceed the byte limit.
    fn append_line_char(
        &mut self,
        output: &mut String,
        initial_len: usize,
        max_append_len: Option<usize>,
        ch: char,
    ) -> io::Result<()> {
        if let Some(max_append_len) = max_append_len {
            append_limited_char(output, initial_len, max_append_len, ch)
        } else {
            output.push(ch);
            Ok(())
        }
    }
}
