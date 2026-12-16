// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================
use std::io;

use qubit_codec_text::CharsetDecodePolicy;
use qubit_codec_text::CharsetDecoder;
use qubit_codec_text::Utf8Codec;
use qubit_io::ByteInput;

use crate::CharsetTextReader;
use crate::LineEndingSet;
use crate::TextLineReader;
use crate::TextReader;
use crate::TextReaderParts;

/// Streaming UTF-8 text reader over a Qubit byte input.
///
/// This is the strict UTF-8 convenience form of [`CharsetTextReader`]. It
/// shares the same buffering and decoder state machine instead of introducing
/// a separate `std::io::Read`-based stream boundary.
///
/// # Type Parameters
///
/// - `I`: Byte input that supplies the encoded UTF-8 stream.
///
/// # Examples
///
/// ```
/// use std::io::Cursor;
///
/// use qubit_io_text::{TextReader, Utf8TextReader};
///
/// let mut reader = Utf8TextReader::new(Cursor::new("hello".as_bytes().to_vec()));
/// let mut text = String::new();
/// reader.read_to_string(&mut text)?;
/// assert_eq!("hello", text);
/// # Ok::<(), std::io::Error>(())
/// ```
#[derive(Debug)]
pub struct Utf8TextReader<I>
where
    I: ByteInput,
{
    /// Retains UTF-8 decoding and unread-input state through the shared charset
    /// reader.
    reader: CharsetTextReader<I, Utf8Codec>,
}

impl<I> Utf8TextReader<I>
where
    I: ByteInput,
{
    /// Creates a strict UTF-8 text reader with the default buffer capacity.
    ///
    /// # Parameters
    ///
    /// - `input`: Qubit byte input to decode lazily.
    ///
    /// # Returns
    ///
    /// Returns a streaming reader. Construction does not read from `input`.
    #[inline]
    #[must_use]
    pub fn new(input: I) -> Self {
        Self {
            reader: CharsetTextReader::new(input, Utf8Codec, CharsetDecodePolicy::report()),
        }
    }

    /// Creates a strict UTF-8 reader with a requested byte buffer capacity.
    ///
    /// # Parameters
    ///
    /// - `input`: Qubit byte input to decode lazily.
    /// - `buffer_capacity`: Requested internal byte buffer capacity.
    ///
    /// # Returns
    ///
    /// Returns a streaming reader. The generic buffered layer raises a
    /// too-small capacity enough to retain an incomplete UTF-8 scalar.
    #[inline]
    #[must_use]
    pub fn with_capacity(input: I, buffer_capacity: usize) -> Self {
        Self {
            reader: CharsetTextReader::new_with_buffer_capacity(
                input,
                Utf8Codec,
                CharsetDecodePolicy::report(),
                buffer_capacity,
            ),
        }
    }

    /// Returns the line endings recognized by this reader.
    #[inline]
    #[must_use]
    pub const fn line_endings(&self) -> LineEndingSet {
        self.reader.line_endings()
    }

    /// Returns a shared reference to the wrapped byte input.
    ///
    /// # Returns
    ///
    /// Returns the wrapped input. It may already be positioned beyond bytes
    /// retained in the reader's internal buffer.
    #[inline(always)]
    #[must_use]
    pub const fn input(&self) -> &I {
        self.reader.input()
    }

    /// Sets the line endings recognized by [`TextLineReader::read_line`].
    ///
    /// # Parameters
    ///
    /// - `line_endings`: Accepted line-ending sequences.
    ///
    /// # Returns
    ///
    /// This reader with the requested line-ending configuration.
    #[inline]
    #[must_use]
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
    /// Returns named components for the input, unread UTF-8 bytes, decoder,
    /// and decoded characters not yet returned by this reader.
    #[must_use = "all returned reader state must be handled"]
    #[inline]
    pub fn into_parts(self) -> TextReaderParts<I, CharsetDecoder<Utf8Codec>> {
        self.reader.into_parts()
    }

    /// Appends decoded UTF-8 text while enforcing a UTF-8 byte limit.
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
    /// # Errors
    ///
    /// Returns input or UTF-8 errors. Returns [`io::ErrorKind::InvalidData`]
    /// and restores `output` to its original length when the decoded text
    /// exceeds `max_append_len`. Previously consumed characters remain
    /// consumed by the reader. If discarding a rejected bounded line was
    /// interrupted, this returns [`io::ErrorKind::InvalidInput`] without
    /// consuming input; resume with a line-reading method.
    #[inline]
    pub fn read_to_string_limited(&mut self, output: &mut String, max_append_len: usize) -> io::Result<usize> {
        self.reader.read_to_string_limited(output, max_append_len)
    }

    /// Appends one decoded UTF-8 line while enforcing a byte limit.
    ///
    /// The limit applies only to text appended by this call. On overflow the
    /// destination is restored and the remainder of the oversized line is
    /// consumed through its configured line ending.
    /// If discarding hits an input error, retry a line-reading method on this
    /// reader to resume with the original limit and line-ending policy; the
    /// original overflow error is then reported once before the next line.
    /// While discard is interrupted, character and string reads return
    /// [`io::ErrorKind::InvalidInput`] without consuming input.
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
    /// Returns input or UTF-8 errors, or [`io::ErrorKind::InvalidData`]
    /// when the decoded line exceeds `max_append_len`.
    #[inline]
    pub fn read_line_limited(&mut self, output: &mut String, max_append_len: usize) -> io::Result<bool> {
        self.reader.read_line_limited(output, max_append_len)
    }
}

impl<I> TextReader for Utf8TextReader<I>
where
    I: ByteInput,
{
    /// Error type returned when reading the byte input or decoding UTF-8 fails.
    type Error = io::Error;

    /// Reads the next Unicode scalar value, returning `None` at end of input.
    ///
    /// # Returns
    ///
    /// Returns `Some(character)` for a decoded scalar value, or `None` when
    /// the input is exhausted.
    ///
    /// # Errors
    ///
    /// Returns an input or UTF-8 decoding error.
    #[inline]
    fn read_char(&mut self) -> Result<Option<char>, Self::Error> {
        self.reader.read_char()
    }

    /// Appends up to `max` decoded characters to `output`.
    ///
    /// # Parameters
    ///
    /// - `output`: Destination for the decoded characters.
    /// - `max`: Maximum number of characters to append.
    ///
    /// # Returns
    ///
    /// Returns the number of characters appended.
    ///
    /// # Errors
    ///
    /// Returns an input or UTF-8 decoding error.
    #[inline]
    fn read_chars(&mut self, output: &mut Vec<char>, max: usize) -> Result<usize, Self::Error> {
        self.reader.read_chars(output, max)
    }

    /// Appends all currently available decoded text to `output`.
    ///
    /// # Parameters
    ///
    /// - `output`: Destination string to append decoded text to.
    ///
    /// # Returns
    ///
    /// Returns the number of bytes appended.
    ///
    /// # Errors
    ///
    /// Returns an input or UTF-8 decoding error.
    #[inline]
    fn read_to_string(&mut self, output: &mut String) -> Result<usize, Self::Error> {
        self.reader.read_to_string(output)
    }
}

impl<I> TextLineReader for Utf8TextReader<I>
where
    I: ByteInput,
{
    /// Reads one line using this reader's configured line-ending policy.
    ///
    /// # Parameters
    ///
    /// - `output`: Destination string to append the line to.
    ///
    /// # Returns
    ///
    /// Returns `true` if a line or final unterminated line was read, and
    /// `false` at EOF when no text was appended.
    ///
    /// # Errors
    ///
    /// Returns an input or UTF-8 decoding error.
    #[inline]
    fn read_line(&mut self, output: &mut String) -> Result<bool, Self::Error> {
        self.reader.read_line(output)
    }
}
