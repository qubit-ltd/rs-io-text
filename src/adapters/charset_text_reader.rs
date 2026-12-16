// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================
use std::io;

use qubit_codec_text::CharsetCodec;
use qubit_codec_text::CharsetDecodePolicy;
use qubit_codec_text::CharsetDecoder;
use qubit_io::ByteInput;

use crate::BufferedTextReader;
use crate::LineEndingSet;
use crate::TextLineReader;
use crate::TextReader;
use crate::TextReaderParts;

/// Text reader that decodes a byte stream with a charset codec.
///
/// This adapter is a charset-specific wrapper around [`BufferedTextReader`]. It
/// constructs the appropriate [`CharsetDecoder`] from the supplied codec and
/// malformed-input policy.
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
/// - `I`: Byte input consumed by the buffered reader.
/// - `C`: Codec that decodes the input bytes into Unicode text.
///
/// # Examples
///
/// ```
/// use std::io::Cursor;
///
/// use qubit_codec_text::{CharsetDecodePolicy, Utf8Codec};
/// use qubit_io_text::{CharsetTextReader, TextReader};
///
/// let mut reader = CharsetTextReader::new(
///     Cursor::new("中文".as_bytes().to_vec()),
///     Utf8Codec,
///     CharsetDecodePolicy::report(),
/// );
/// let mut text = String::new();
/// reader.read_to_string(&mut text)?;
/// assert_eq!("中文", text);
/// # Ok::<(), std::io::Error>(())
/// ```
#[derive(Debug)]
pub struct CharsetTextReader<I, C>
where
    I: ByteInput,
    C: CharsetCodec<Unit = u8>,
{
    /// Owns the byte input, decoder state, and unread text buffers delegated to
    /// the streaming layer.
    reader: BufferedTextReader<I, CharsetDecoder<C>>,
}

impl<I, C> CharsetTextReader<I, C>
where
    I: ByteInput,
    C: CharsetCodec<Unit = u8>,
{
    /// Creates a charset text reader with the default buffer capacity.
    ///
    /// # Parameters
    ///
    /// - `input`: Byte reader to decode lazily.
    /// - `codec`: Byte-oriented charset codec used by the input.
    /// - `policy`: Malformed and incomplete-EOF input handling policy.
    ///
    /// # Returns
    ///
    /// Returns a streaming text reader. Construction does not read from
    /// `input`; I/O and decode errors are reported by read methods.
    #[must_use]
    #[inline]
    pub fn new(input: I, codec: C, policy: CharsetDecodePolicy) -> Self {
        let decoder = CharsetDecoder::with_policy(codec, policy);
        Self {
            reader: BufferedTextReader::new(input, decoder),
        }
    }

    /// Creates a charset text reader with a requested byte buffer capacity.
    ///
    /// # Parameters
    ///
    /// - `input`: Byte reader to decode lazily.
    /// - `codec`: Byte-oriented charset codec used by the input.
    /// - `policy`: Malformed and incomplete-EOF input handling policy.
    /// - `buffer_capacity`: Requested internal byte buffer capacity.
    ///
    /// # Returns
    ///
    /// Returns a streaming text reader. The generic buffered text layer raises
    /// too-small capacities enough to retain built-in charset tails.
    #[must_use]
    #[inline]
    pub fn new_with_buffer_capacity(input: I, codec: C, policy: CharsetDecodePolicy, buffer_capacity: usize) -> Self {
        let decoder = CharsetDecoder::with_policy(codec, policy);
        Self {
            reader: BufferedTextReader::with_capacity(input, decoder, buffer_capacity),
        }
    }

    /// Returns the line endings recognized by this reader.
    #[must_use]
    #[inline]
    pub const fn line_endings(&self) -> LineEndingSet {
        self.reader.line_endings()
    }

    /// Returns a shared reference to the wrapped byte reader.
    ///
    /// # Returns
    ///
    /// Returns the wrapped byte reader. It may already be positioned beyond
    /// bytes retained in this reader's internal buffer.
    #[must_use = "use the returned reference to access the wrapped byte reader"]
    #[inline(always)]
    pub const fn input(&self) -> &I {
        self.reader.inner()
    }

    /// Sets the line endings recognized by [`TextLineReader::read_line`].
    ///
    /// # Parameters
    /// - `line_endings`: Accepted line-ending sequences.
    ///
    /// # Returns
    /// This reader with the requested line-ending configuration.
    #[must_use]
    #[inline]
    pub fn with_line_endings(mut self, line_endings: LineEndingSet) -> Self {
        self.reader = self.reader.with_line_endings(line_endings);
        self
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
    #[inline]
    pub fn into_parts(self) -> TextReaderParts<I, CharsetDecoder<C>> {
        self.reader.into_parts()
    }

    /// Appends decoded text while enforcing a UTF-8 byte limit.
    ///
    /// # Parameters
    ///
    /// - `output`: Destination string to append to.
    /// - `max_append_len`: Maximum UTF-8 byte length appended by this call.
    ///
    /// # Returns
    ///
    /// Returns the number of Unicode scalar values appended to `output`.
    ///
    /// If discarding an oversized line was interrupted by an input error, this
    /// method returns [`io::ErrorKind::InvalidInput`] without consuming more
    /// input. Resume with a line-reading method to continue discarding that
    /// line.
    ///
    /// # Errors
    ///
    /// Returns input or decoding errors. Returns [`io::ErrorKind::InvalidData`]
    /// and restores `output` to its original length when the decoded text
    /// exceeds `max_append_len`. Previously consumed characters remain
    /// consumed by the reader. Returns [`io::ErrorKind::InvalidInput`] without
    /// consuming more input if an oversized-line discard was interrupted; use
    /// a line-reading method to resume.
    pub fn read_to_string_limited(&mut self, output: &mut String, max_append_len: usize) -> io::Result<usize> {
        self.reader.read_to_string_limited(output, max_append_len)
    }

    /// Appends one decoded line while enforcing a UTF-8 byte limit.
    ///
    /// The limit applies only to text appended by this call. On overflow the
    /// destination is restored and the remainder of the oversized line is
    /// consumed through its configured line ending.
    /// If discarding hits an input error, retry a line-reading method on this
    /// reader to resume with the original limit and line-ending policy; the
    /// original overflow error is then reported once before the next line.
    ///
    /// # Parameters
    ///
    /// - `output`: Destination string to append to.
    /// - `max_append_len`: Maximum UTF-8 byte length appended by this call.
    ///
    /// # Returns
    ///
    /// Returns `true` when a line or final unterminated line was read, or
    /// `false` at EOF with no text appended.
    ///
    /// # Errors
    ///
    /// Returns input or decoding errors, or [`io::ErrorKind::InvalidData`]
    /// when the decoded line exceeds `max_append_len`.
    pub fn read_line_limited(&mut self, output: &mut String, max_append_len: usize) -> io::Result<bool> {
        self.reader.read_line_limited(output, max_append_len)
    }
}

impl<I, C> TextReader for CharsetTextReader<I, C>
where
    I: ByteInput,
    C: CharsetCodec<Unit = u8>,
{
    /// The I/O error type used for byte-input and charset-decoding failures.
    type Error = io::Error;

    /// Reads the next decoded Unicode scalar value, returning `None` at EOF.
    ///
    /// If discarding an oversized line was interrupted by an input error, this
    /// method returns [`io::ErrorKind::InvalidInput`] without consuming more
    /// input. Resume with a line-reading method to continue discarding that
    /// line.
    #[inline]
    fn read_char(&mut self) -> Result<Option<char>, Self::Error> {
        self.reader.read_char()
    }

    /// Appends up to `max` decoded characters and returns the appended count.
    ///
    /// If decoding fails, characters already appended remain in `output`.
    /// A zero-length read returns `0`. If discarding an oversized line was
    /// interrupted by an input error, a nonzero read returns
    /// [`io::ErrorKind::InvalidInput`] without consuming more input; resume
    /// with a line-reading method to continue discarding that line.
    ///
    /// # Parameters
    ///
    /// - `output`: Destination vector to append decoded characters to.
    /// - `max`: Maximum number of characters to append.
    #[inline]
    fn read_chars(&mut self, output: &mut Vec<char>, max: usize) -> Result<usize, Self::Error> {
        self.reader.read_chars(output, max)
    }

    /// Appends all remaining decoded text and returns the appended character
    /// count.
    ///
    /// If reading or decoding fails, any text already appended remains in
    /// `output`.
    /// If discarding an oversized line was interrupted by an input error, this
    /// method returns [`io::ErrorKind::InvalidInput`] without consuming more
    /// input. Resume with a line-reading method to continue discarding that
    /// line.
    ///
    /// # Parameters
    ///
    /// - `output`: Destination string to append decoded text to.
    #[inline]
    fn read_to_string(&mut self, output: &mut String) -> Result<usize, Self::Error> {
        self.reader.read_to_string(output)
    }
}

impl<I, C> TextLineReader for CharsetTextReader<I, C>
where
    I: ByteInput,
    C: CharsetCodec<Unit = u8>,
{
    /// Reads one decoded line using this reader's configured line endings.
    ///
    /// Returns `false` at EOF when no text was appended. On an I/O or decoding
    /// error, text appended before the error remains in `output`.
    ///
    /// # Parameters
    ///
    /// - `output`: Destination string to append the decoded line to.
    #[inline]
    fn read_line(&mut self, output: &mut String) -> Result<bool, Self::Error> {
        self.reader.read_line(output)
    }
}
