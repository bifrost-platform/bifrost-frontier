// This file is part of Frontier.

// Copyright (C) Parity Technologies (UK) Ltd.
// SPDX-License-Identifier: Apache-2.0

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

use frame_support::dispatch::{DispatchInfo, GetDispatchInfo};
use scale_codec::Encode;
#[allow(deprecated)]
use sp_runtime::{
	generic::ExtrinsicFormat,
	traits::{
		transaction_extension::TransactionExtension, Applyable, AsTransactionAuthorizedOrigin,
		DispatchInfoOf, DispatchTransaction, Dispatchable, ExtensionVariant, InvalidVersion,
		MaybeDisplay, Member, Pipeline, PostDispatchInfoOf, ValidateUnsigned,
	},
	transaction_validity::{
		InvalidTransaction, TransactionSource, TransactionValidity, TransactionValidityError,
	},
	Debug,
};

use crate::SelfContainedCall;

#[derive(Clone, Eq, PartialEq, Debug)]
pub enum CheckedSignature<
	AccountId,
	Extension,
	SelfContainedSignedInfo,
	ExtensionOtherVersions = InvalidVersion,
> {
	GenericDelegated(ExtrinsicFormat<AccountId, Extension, ExtensionOtherVersions>),
	SelfContained(SelfContainedSignedInfo),
}

/// Definition of something that the external world might want to say; its
/// existence implies that it has been checked and is good, particularly with
/// regards to the signature.
#[derive(Clone, Eq, PartialEq, Debug)]
pub struct CheckedExtrinsic<
	AccountId,
	Call,
	Extension,
	SelfContainedSignedInfo,
	ExtensionOtherVersions = InvalidVersion,
> {
	/// Who this purports to be from and the number of extrinsics have come before
	/// from the same signer, if anyone (note this is not a signature).
	pub signed:
		CheckedSignature<AccountId, Extension, SelfContainedSignedInfo, ExtensionOtherVersions>,

	/// The function that should be called.
	pub function: Call,
}

impl<AccountId, Call, Extension, SelfContainedSignedInfo, ExtensionOtherVersions> GetDispatchInfo
	for CheckedExtrinsic<
		AccountId,
		Call,
		Extension,
		SelfContainedSignedInfo,
		ExtensionOtherVersions,
	>
where
	Call: GetDispatchInfo + Dispatchable,
	ExtensionOtherVersions: Pipeline<Call>,
{
	/// Includes the weight of the transaction extensions only for the pipelines of version 1 and
	/// up. Version 0 transactions leave it out, as Frontier always has, so their weight and fee
	/// stay as they were.
	fn get_dispatch_info(&self) -> DispatchInfo {
		let mut info = self.function.get_dispatch_info();
		if let CheckedSignature::GenericDelegated(ExtrinsicFormat::General(
			ExtensionVariant::Other(extension),
		)) = &self.signed
		{
			info.extension_weight = extension.weight(&self.function);
		}
		info
	}
}

impl<AccountId, Call, Extension, SelfContainedSignedInfo, ExtensionOtherVersions, Origin> Applyable
	for CheckedExtrinsic<
		AccountId,
		Call,
		Extension,
		SelfContainedSignedInfo,
		ExtensionOtherVersions,
	>
where
	AccountId: Member + MaybeDisplay,
	Call: Member
		+ Dispatchable<RuntimeOrigin = Origin>
		+ Encode
		+ SelfContainedCall<SignedInfo = SelfContainedSignedInfo>,
	Extension: TransactionExtension<Call>,
	ExtensionOtherVersions: Pipeline<Call>,
	Origin: From<Option<AccountId>> + AsTransactionAuthorizedOrigin,
	SelfContainedSignedInfo: Send + Sync + 'static,
{
	type Call = Call;

	#[allow(deprecated)]
	fn validate<U: ValidateUnsigned<Call = Self::Call>>(
		&self,
		source: TransactionSource,
		info: &DispatchInfoOf<Self::Call>,
		len: usize,
	) -> TransactionValidity {
		use CheckedSignature::*;
		match &self.signed {
			GenericDelegated(format) => match format {
				ExtrinsicFormat::Bare => {
					let inherent_validation = U::validate_unsigned(source, &self.function)?;
					#[allow(deprecated)]
					let legacy_validation = Extension::bare_validate(&self.function, info, len)?;
					Ok(legacy_validation.combine_with(inherent_validation))
				}
				ExtrinsicFormat::Signed(ref signer, ref extension) => {
					let origin = Some(signer.clone()).into();
					extension
						.validate_only(origin, &self.function, info, len, source, 0)
						.map(|x| x.0)
				}
				ExtrinsicFormat::General(ref extension) => {
					extension.validate_only(None.into(), &self.function, info, len, source)
				}
			},
			SelfContained(signed_info) => self
				.function
				.validate_self_contained(signed_info, info, len)
				.ok_or(TransactionValidityError::Invalid(
					InvalidTransaction::BadProof,
				))?,
		}
	}

	#[allow(deprecated)]
	fn apply<U: ValidateUnsigned<Call = Self::Call>>(
		self,
		info: &DispatchInfoOf<Self::Call>,
		len: usize,
	) -> sp_runtime::ApplyExtrinsicResultWithInfo<PostDispatchInfoOf<Self::Call>> {
		match self.signed {
			CheckedSignature::GenericDelegated(format) => match format {
				ExtrinsicFormat::Bare => {
					U::pre_dispatch(&self.function)?;
					// TODO: Separate logic from `TransactionExtension` into a new `InherentExtension`
					// interface.
					Extension::bare_validate_and_prepare(&self.function, info, len)?;
					let res = self.function.dispatch(None.into());
					let mut post_info = res.unwrap_or_else(|err| err.post_info);
					let pd_res = res.map(|_| ()).map_err(|e| e.error);
					// TODO: Separate logic from `TransactionExtension` into a new `InherentExtension`
					// interface.
					Extension::bare_post_dispatch(info, &mut post_info, len, &pd_res)?;
					Ok(res)
				}
				ExtrinsicFormat::Signed(signer, extension) => {
					extension.dispatch_transaction(Some(signer).into(), self.function, info, len, 0)
				}
				ExtrinsicFormat::General(extension) => {
					extension.dispatch_transaction(None.into(), self.function, info, len)
				}
			},
			CheckedSignature::SelfContained(signed_info) => {
				// If pre-dispatch fail, the block must be considered invalid
				self.function
					.pre_dispatch_self_contained(&signed_info, info, len)
					.ok_or(TransactionValidityError::Invalid(
						InvalidTransaction::BadProof,
					))??;
				let res = self.function.apply_self_contained(signed_info).ok_or(
					TransactionValidityError::Invalid(InvalidTransaction::BadProof),
				)?;
				let mut post_info = match res {
					Ok(info) => info,
					Err(err) => err.post_info,
				};
				Extension::bare_post_dispatch(
					info,
					&mut post_info,
					len,
					&res.map(|_| ()).map_err(|e| e.error),
				)?;
				Ok(res)
			}
		}
	}
}
