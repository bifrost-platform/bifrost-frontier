// SPDX-License-Identifier: Apache-2.0
// This file is part of Frontier.
//
// Copyright (c) 2017-2020 Parity Technologies (UK) Ltd.
//
// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
// 	http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

use frame_support::{
	dispatch::{DispatchInfo, GetDispatchInfo},
	traits::{InherentBuilder, SignedTransactionBuilder},
};
use scale_codec::{Decode, DecodeWithMemTracking, Encode, Error as CodecError, Input};
use scale_info::{meta_type, prelude::vec, Path, Type, TypeInfo, TypeParameter};
use sp_runtime::{
	generic::{self, Preamble},
	traits::{
		self, Checkable, DecodeWithVersionWithMemTracking, Dispatchable, ExtensionVariant,
		ExtrinsicCall, ExtrinsicLike, ExtrinsicMetadata, IdentifyAccount, InvalidVersion,
		LazyExtrinsic, MaybeDisplay, Member, Pipeline, PipelineVersion, TransactionExtension,
	},
	transaction_validity::{InvalidTransaction, TransactionValidityError},
	Debug, OpaqueExtrinsic,
};

use crate::{CheckedExtrinsic, CheckedSignature, SelfContainedCall};

/// A extrinsic right from the external world. This is unchecked and so
/// can contain a signature.
///
/// `ExtensionOtherVersions` are the transaction extension pipelines a general (v5) transaction
/// may use besides version 0, as in [`generic::UncheckedExtrinsic`].
#[derive(PartialEq, Eq, Clone, Encode, Debug)]
pub struct UncheckedExtrinsic<
	Address,
	Call,
	Signature,
	Extension,
	ExtensionOtherVersions = InvalidVersion,
>(pub generic::UncheckedExtrinsic<Address, Call, Signature, Extension, ExtensionOtherVersions>);

// Written out to describe the type as it was before `ExtensionOtherVersions`: a skipped type
// parameter would still be listed, so every runtime's metadata would change.
impl<Address, Call, Signature, Extension, ExtensionOtherVersions> TypeInfo
	for UncheckedExtrinsic<Address, Call, Signature, Extension, ExtensionOtherVersions>
where
	Address: TypeInfo + 'static,
	Call: TypeInfo + 'static,
	Signature: TypeInfo + 'static,
	Extension: TypeInfo + 'static,
	ExtensionOtherVersions: TypeInfo + 'static,
{
	type Identity = Self;

	fn type_info() -> Type {
		Type::builder()
			.path(Path::new("UncheckedExtrinsic", module_path!()))
			.type_params(vec![
				TypeParameter::new("Address", Some(meta_type::<Address>())),
				TypeParameter::new("Call", Some(meta_type::<Call>())),
				TypeParameter::new("Signature", Some(meta_type::<Signature>())),
				TypeParameter::new("Extension", Some(meta_type::<Extension>())),
			])
			.docs(&[
				"A extrinsic right from the external world. This is unchecked and so",
				"can contain a signature.",
			])
			.composite(scale_info::build::Fields::unnamed().field(|f| {
				f.ty::<generic::UncheckedExtrinsic<
					Address,
					Call,
					Signature,
					Extension,
					ExtensionOtherVersions,
				>>()
				.type_name("generic::UncheckedExtrinsic<Address, Call, Signature, Extension>")
			}))
	}
}

impl<Address, Call, Signature, Extension, ExtensionOtherVersions> Decode
	for UncheckedExtrinsic<Address, Call, Signature, Extension, ExtensionOtherVersions>
where
	generic::UncheckedExtrinsic<Address, Call, Signature, Extension, ExtensionOtherVersions>:
		Decode,
{
	fn decode<I: Input>(input: &mut I) -> Result<Self, CodecError> {
		generic::UncheckedExtrinsic::decode(input).map(Self)
	}
}

impl<Address, Call, Signature, Extension, ExtensionOtherVersions> DecodeWithMemTracking
	for UncheckedExtrinsic<Address, Call, Signature, Extension, ExtensionOtherVersions>
where
	generic::UncheckedExtrinsic<Address, Call, Signature, Extension, ExtensionOtherVersions>:
		DecodeWithMemTracking,
{
}

impl<Address, Call, Signature, Extension, ExtensionOtherVersions>
	UncheckedExtrinsic<Address, Call, Signature, Extension, ExtensionOtherVersions>
{
	/// New instance of a signed extrinsic aka "transaction".
	pub fn new_signed(
		function: Call,
		signed: Address,
		signature: Signature,
		tx_ext: Extension,
	) -> Self {
		Self(generic::UncheckedExtrinsic::new_signed(
			function, signed, signature, tx_ext,
		))
	}

	/// New instance of an unsigned extrinsic aka "inherent".
	pub fn new_bare(function: Call) -> Self {
		Self(generic::UncheckedExtrinsic::new_bare(function))
	}
}

impl<
		Address: TypeInfo,
		Call: TypeInfo,
		Signature: TypeInfo,
		Extension: TypeInfo,
		ExtensionOtherVersions,
	> ExtrinsicLike
	for UncheckedExtrinsic<Address, Call, Signature, Extension, ExtensionOtherVersions>
{
	fn is_bare(&self) -> bool {
		ExtrinsicLike::is_bare(&self.0)
	}
}

impl<Address, AccountId, Call, Signature, Extension, ExtensionOtherVersions, Lookup>
	Checkable<Lookup>
	for UncheckedExtrinsic<Address, Call, Signature, Extension, ExtensionOtherVersions>
where
	Address: Member + MaybeDisplay,
	Call: Encode + Member + SelfContainedCall,
	Signature: Member + traits::Verify,
	<Signature as traits::Verify>::Signer: IdentifyAccount<AccountId = AccountId>,
	Extension: Encode + TransactionExtension<Call>,
	AccountId: Member + MaybeDisplay,
	Lookup: traits::Lookup<Source = Address, Target = AccountId>,
{
	type Checked = CheckedExtrinsic<
		AccountId,
		Call,
		Extension,
		<Call as SelfContainedCall>::SignedInfo,
		ExtensionOtherVersions,
	>;

	fn check(self, lookup: &Lookup) -> Result<Self::Checked, TransactionValidityError> {
		if self.0.function.is_self_contained() {
			// A self-contained call carries its own signature, so it comes as a bare extrinsic.
			// Signed or general, its extension data would ride along unchecked and unpaid.
			if !matches!(self.0.preamble, Preamble::Bare(_)) {
				return Err(TransactionValidityError::Invalid(
					InvalidTransaction::BadProof,
				));
			}

			let signed_info = self.0.function.check_self_contained().ok_or(
				TransactionValidityError::Invalid(InvalidTransaction::BadProof),
			)??;
			Ok(CheckedExtrinsic {
				signed: CheckedSignature::SelfContained(signed_info),
				function: self.0.function,
			})
		} else {
			let checked = Checkable::<Lookup>::check(self.0, lookup)?;
			Ok(CheckedExtrinsic {
				signed: CheckedSignature::GenericDelegated(checked.format),
				function: checked.function,
			})
		}
	}

	#[cfg(feature = "try-runtime")]
	fn unchecked_into_checked_i_know_what_i_am_doing(
		self,
		lookup: &Lookup,
	) -> Result<Self::Checked, TransactionValidityError> {
		use generic::ExtrinsicFormat;
		if self.0.function.is_self_contained() {
			match self.0.function.check_self_contained() {
				Some(signed_info) => Ok(CheckedExtrinsic {
					signed: match signed_info {
						Ok(info) => CheckedSignature::SelfContained(info),
						_ => CheckedSignature::GenericDelegated(ExtrinsicFormat::Bare),
					},
					function: self.0.function,
				}),
				None => Ok(CheckedExtrinsic {
					signed: CheckedSignature::GenericDelegated(ExtrinsicFormat::Bare),
					function: self.0.function,
				}),
			}
		} else {
			let checked =
				Checkable::<Lookup>::unchecked_into_checked_i_know_what_i_am_doing(self.0, lookup)?;
			Ok(CheckedExtrinsic {
				signed: CheckedSignature::GenericDelegated(checked.format),
				function: checked.function,
			})
		}
	}
}

impl<Address, Call, Signature, Extension, ExtensionOtherVersions> ExtrinsicMetadata
	for UncheckedExtrinsic<Address, Call, Signature, Extension, ExtensionOtherVersions>
where
	Call: Dispatchable,
	Extension: TransactionExtension<Call>,
{
	const VERSIONS: &'static [u8] = generic::UncheckedExtrinsic::<
		Address,
		Call,
		Signature,
		Extension,
		ExtensionOtherVersions,
	>::VERSIONS;
	type TransactionExtensionPipelines = <generic::UncheckedExtrinsic<
		Address,
		Call,
		Signature,
		Extension,
		ExtensionOtherVersions,
	> as ExtrinsicMetadata>::TransactionExtensionPipelines;
}

impl<Address, Call, Signature, Extension, ExtensionOtherVersions> ExtrinsicCall
	for UncheckedExtrinsic<Address, Call, Signature, Extension, ExtensionOtherVersions>
where
	Address: TypeInfo,
	Call: TypeInfo,
	Signature: TypeInfo,
	Extension: TypeInfo,
{
	type Call = Call;

	fn call(&self) -> &Self::Call {
		&self.0.function
	}

	fn into_call(self) -> Self::Call {
		self.0.function
	}
}

impl<Address, Call, Signature, Extension, ExtensionOtherVersions> GetDispatchInfo
	for UncheckedExtrinsic<Address, Call, Signature, Extension, ExtensionOtherVersions>
where
	Call: GetDispatchInfo + Dispatchable,
	Extension: TransactionExtension<Call>,
	ExtensionOtherVersions: Pipeline<Call>,
{
	/// As [`CheckedExtrinsic`]: only pipelines of version 1 and up count their extension weight.
	fn get_dispatch_info(&self) -> DispatchInfo {
		let mut info = self.0.function.get_dispatch_info();
		if let Preamble::General(ExtensionVariant::Other(extension)) = &self.0.preamble {
			info.extension_weight = extension.weight(&self.0.function);
		}
		info
	}
}

#[cfg(feature = "serde")]
impl<Address: Encode, Signature: Encode, Call, Extension, ExtensionOtherVersions> serde::Serialize
	for UncheckedExtrinsic<Address, Call, Signature, Extension, ExtensionOtherVersions>
where
	Call: Encode + Dispatchable,
	Extension: Encode + TransactionExtension<Call>,
	ExtensionOtherVersions: Encode + PipelineVersion,
{
	fn serialize<S>(&self, seq: S) -> Result<S::Ok, S::Error>
	where
		S: ::serde::Serializer,
	{
		self.0.serialize(seq)
	}
}

#[cfg(feature = "serde")]
impl<'a, Address, Signature, Call, Extension, ExtensionOtherVersions> serde::Deserialize<'a>
	for UncheckedExtrinsic<Address, Call, Signature, Extension, ExtensionOtherVersions>
where
	Address: DecodeWithMemTracking,
	Signature: DecodeWithMemTracking,
	Call: Dispatchable + DecodeWithMemTracking,
	Extension: DecodeWithMemTracking + TransactionExtension<Call>,
	ExtensionOtherVersions: DecodeWithVersionWithMemTracking,
{
	fn deserialize<D>(de: D) -> Result<Self, D::Error>
	where
		D: serde::Deserializer<'a>,
	{
		<generic::UncheckedExtrinsic<Address, Call, Signature, Extension, ExtensionOtherVersions>>::deserialize(de)
			.map(Self)
	}
}

impl<Address, Signature, Call, Extension, ExtensionOtherVersions> SignedTransactionBuilder
	for UncheckedExtrinsic<Address, Call, Signature, Extension, ExtensionOtherVersions>
where
	Address: TypeInfo,
	Signature: TypeInfo,
	Call: TypeInfo,
	Extension: TypeInfo,
{
	type Address = Address;
	type Signature = Signature;
	type Extension = Extension;

	fn new_signed_transaction(
		call: Self::Call,
		signed: Address,
		signature: Signature,
		tx_ext: Extension,
	) -> Self {
		generic::UncheckedExtrinsic::new_signed(call, signed, signature, tx_ext).into()
	}
}

impl<Address, Signature, Call, Extension, ExtensionOtherVersions> InherentBuilder
	for UncheckedExtrinsic<Address, Call, Signature, Extension, ExtensionOtherVersions>
where
	Address: TypeInfo,
	Signature: TypeInfo,
	Call: TypeInfo,
	Extension: TypeInfo,
{
	fn new_inherent(call: Self::Call) -> Self {
		generic::UncheckedExtrinsic::new_bare(call).into()
	}
}

impl<Address, Call, Signature, Extension, ExtensionOtherVersions>
	From<UncheckedExtrinsic<Address, Call, Signature, Extension, ExtensionOtherVersions>>
	for OpaqueExtrinsic
where
	Address: Encode,
	Signature: Encode,
	Call: Encode,
	Extension: Encode,
	ExtensionOtherVersions: Encode + PipelineVersion,
{
	fn from(
		extrinsic: UncheckedExtrinsic<Address, Call, Signature, Extension, ExtensionOtherVersions>,
	) -> Self {
		extrinsic.0.into()
	}
}

impl<Address, Call, Signature, Extension, ExtensionOtherVersions>
	From<generic::UncheckedExtrinsic<Address, Call, Signature, Extension, ExtensionOtherVersions>>
	for UncheckedExtrinsic<Address, Call, Signature, Extension, ExtensionOtherVersions>
{
	fn from(
		utx: generic::UncheckedExtrinsic<
			Address,
			Call,
			Signature,
			Extension,
			ExtensionOtherVersions,
		>,
	) -> Self {
		Self(utx)
	}
}

impl<Address, Call, Signature, Extension, ExtensionOtherVersions> LazyExtrinsic
	for UncheckedExtrinsic<Address, Call, Signature, Extension, ExtensionOtherVersions>
where
	generic::UncheckedExtrinsic<Address, Call, Signature, Extension, ExtensionOtherVersions>:
		LazyExtrinsic,
{
	fn decode_unprefixed(data: &[u8]) -> Result<Self, CodecError> {
		Ok(Self(LazyExtrinsic::decode_unprefixed(data)?))
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use scale_info::TypeDef;

	#[test]
	fn type_info_is_as_before_the_extension_versions() {
		let ty = UncheckedExtrinsic::<u8, u16, u32, u64>::type_info();
		let params: Vec<_> = ty.type_params.iter().map(|p| p.name).collect();
		assert_eq!(params, ["Address", "Call", "Signature", "Extension"]);
		let TypeDef::Composite(composite) = ty.type_def else {
			panic!("a composite type")
		};
		assert_eq!(
			composite.fields[0].type_name,
			Some("generic::UncheckedExtrinsic<Address, Call, Signature, Extension>")
		);
	}
}
