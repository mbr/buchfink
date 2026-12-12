//! Ordered fields shared by the payment message families.

/// Checks the XML spelling of an IBAN, not its checksum or national length.
pub(crate) fn iban(value: &str) -> bool {
    let bytes = value.as_bytes();
    (5..=34).contains(&bytes.len())
        && bytes[..2].iter().all(u8::is_ascii_uppercase)
        && bytes[2..4].iter().all(u8::is_ascii_digit)
        && bytes[4..].iter().all(u8::is_ascii_alphanumeric)
}

/// Checks the lowercase UUIDv4 spelling required for a UETR.
pub(crate) fn uetr(value: &str) -> bool {
    value.len() == 36
        && value.bytes().enumerate().all(|(index, byte)| match index {
            8 | 13 | 18 | 23 => byte == b'-',
            14 => byte == b'4',
            19 => matches!(byte, b'8' | b'9' | b'a' | b'b'),
            _ => matches!(byte, b'0'..=b'9' | b'a'..=b'f'),
        })
}

/// Checks the shape of a legal entity identifier, not registry membership.
pub(crate) fn lei(value: &str) -> bool {
    value.len() == 20
        && value
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
        && value.as_bytes()[18..].iter().all(u8::is_ascii_digit)
}

/// Defines cardinality rules locally so each format can implement its own
/// lexical checks for common Rust types like `String` and `Decimal`.
macro_rules! payment_fields {
    () => {
        /// The enclosing reader or writer supplies the record number.
        pub(super) type Result<T> = std::result::Result<T, &'static str>;

        /// One occurrence of a field in a given message version.
        pub(super) trait Value: Sized {
            /// Interprets an element in the selected version.
            fn decode(field: &Element, version: Version) -> Result<Self>;
            /// Builds a validated element without writing to the sink.
            fn encode(&self, name: &str, version: Version) -> Result<Element>;
        }

        impl<T: Value> Value for Box<T> {
            fn decode(field: &Element, version: Version) -> Result<Self> {
                T::decode(field, version).map(Box::new)
            }

            fn encode(&self, name: &str, version: Version) -> Result<Element> {
                (**self).encode(name, version)
            }
        }

        /// Required, optional or repeated occurrences in an ordered sequence.
        pub(super) trait Field: Sized {
            /// Consumes matching children at the current position only.
            fn read<'a>(
                children: &mut Peekable<impl Iterator<Item = &'a Element>>,
                name: &str,
                version: Version,
            ) -> Result<Self>;
            /// Appends the occurrences in order.
            fn append(&self, parent: &mut Element, name: &str, version: Version) -> Result<()>;
        }

        impl<T: Value> Field for T {
            fn read<'a>(
                children: &mut Peekable<impl Iterator<Item = &'a Element>>,
                name: &str,
                version: Version,
            ) -> Result<Self> {
                Option::read(children, name, version)?
                    .ok_or("missing or out-of-order required field")
            }

            fn append(&self, parent: &mut Element, name: &str, version: Version) -> Result<()> {
                parent.push(self.encode(name, version)?);
                Ok(())
            }
        }

        impl<T: Value> Field for Option<T> {
            fn read<'a>(
                children: &mut Peekable<impl Iterator<Item = &'a Element>>,
                name: &str,
                version: Version,
            ) -> Result<Self> {
                children
                    .next_if(|item| item.name() == name)
                    .map(|item| T::decode(item, version))
                    .transpose()
            }

            fn append(&self, parent: &mut Element, name: &str, version: Version) -> Result<()> {
                if let Some(value) = self {
                    value.append(parent, name, version)?;
                }
                Ok(())
            }
        }

        impl<T: Value> Field for Vec<T> {
            fn read<'a>(
                children: &mut Peekable<impl Iterator<Item = &'a Element>>,
                name: &str,
                version: Version,
            ) -> Result<Self> {
                let mut values = Vec::new();
                while let Some(value) = Option::read(children, name, version)? {
                    values.push(value);
                }
                Ok(values)
            }

            fn append(&self, parent: &mut Element, name: &str, version: Version) -> Result<()> {
                for value in self {
                    value.append(parent, name, version)?;
                }
                Ok(())
            }
        }
    };
}

pub(crate) use payment_fields;

/// Derives payment initiation fields and both codecs from schema order.
/// A leading identification block may be flattened into its containing type.
macro_rules! sequence {
    ($(#[$meta:meta])* struct $type:ident {
        $($wrapper:literal {
            $($(#[$id_doc:meta])* $id:ident: $id_ty:ty => $id_name:literal,)*
        })?
        $($(#[$doc:meta])* $field:ident: $ty:ty => $name:literal,)*
    }) => {
        $(#[$meta])*
        #[derive(Clone, Debug, Eq, PartialEq)]
        pub struct $type {
            $($($(#[$id_doc])* pub $id: $id_ty,)*)?
            $($(#[$doc])* pub $field: $ty,)*
        }

        impl Value for $type {
            fn decode(element: &Element, version: Version) -> fields::Result<Self> {
                fields::check_sequence(element, version)?;
                let mut children = element.children().peekable();
                $(
                    let block = children.next_if(|x| x.name() == $wrapper)
                        .ok_or("missing identification block")?;
                    block.check_container()?;
                    let mut ids = block.children().peekable();
                    $(let $id = fields::Field::read(&mut ids, fields::tag($id_name, version), version)?;)*
                    if ids.next().is_some() {
                        return Err("unexpected or duplicate identification field");
                    }
                )?
                let result = Self {
                    $($($id,)*)?
                    $($field: fields::Field::read(&mut children, fields::tag($name, version), version)?,)*
                };
                if children.next().is_some() {
                    return Err("unexpected, duplicate or out-of-order field");
                }
                Ok(result)
            }

            fn encode(&self, name: &str, version: Version) -> fields::Result<Element> {
                let mut element = Element::new(name);
                $(
                    let mut block = Element::new($wrapper);
                    $(fields::Field::append(&self.$id, &mut block, fields::tag($id_name, version), version)?;)*
                    element.push(block);
                )?
                $(fields::Field::append(&self.$field, &mut element, fields::tag($name, version), version)?;)*
                fields::check_sequence(&element, version)?;
                Ok(element)
            }
        }
    };
}

pub(crate) use sequence;
