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

use frame_support::{
	assert_err, assert_ok, dispatch::GetDispatchInfo, unsigned::TransactionValidityError,
};
use sp_runtime::{
	traits::Applyable,
	transaction_validity::{InvalidTransaction, ValidTransactionBuilder},
};
use std::str::FromStr;

use crate::{
	mock::*, CallOrCreateInfo, Event, RawOrigin, Transaction, TransactionAction, H160, H256, U256,
};
use fp_self_contained::CheckedExtrinsic;

mod eip1559;
mod eip2930;
mod eip7702;
mod eip7825;
mod legacy;

// This ERC-20 contract mints the maximum amount of tokens to the contract creator.
// pragma solidity ^0.5.0;`
// import "https://github.com/OpenZeppelin/openzeppelin-contracts/blob/v2.5.1/contracts/token/ERC20/ERC20.sol";
// contract MyToken is ERC20 {
//	 constructor() public { _mint(msg.sender, 2**256 - 1); }
// }
pub const ERC20_CONTRACT_BYTECODE: &str = include_str!("./res/erc20_contract_bytecode.txt");

// pragma solidity ^0.6.6;
// contract Test {
//      function foo() external pure returns (bool) {
// 	 		return true;
//     }
//
//     function bar() external pure {
// 	 		require(false, "very_long_error_msg_that_we_expect_to_be_trimmed_away");
// 	   }
// }
pub const TEST_CONTRACT_CODE: &str = "608060405234801561001057600080fd5b50610129806100206000396000f3fe6080604052348015600f57600080fd5b506004361060325760003560e01c8063c2985578146037578063febb0f7e146055575b600080fd5b603d605d565b60405180821515815260200191505060405180910390f35b605b6066565b005b60006001905090565b600060bc576040517f08c379a00000000000000000000000000000000000000000000000000000000081526004018080602001828103825260358152602001806100bf6035913960400191505060405180910390fd5b56fe766572795f6c6f6e675f6572726f725f6d73675f746861745f77655f6578706563745f746f5f62655f7472696d6d65645f61776179a26469706673582212207af96dd688d3a3adc999c619e6073d5b6056c72c79ace04a90ea4835a77d179364736f6c634300060c0033";

// pragma solidity ^0.8.2;
// contract Foo {
//  function newBar() // 2fc11060
//    public
//    returns(Bar newContract)
//  {
//    Bar b = new Bar();
//    return b;
//  }
//}

// contract Bar {
//  function getNumber()
//    public
//    pure
//    returns (uint32 number)
//  {
//    return 10;
//  }
//}
pub const FOO_BAR_CONTRACT_CREATOR_BYTECODE: &str =
	include_str!("./res/foo_bar_contract_creator.txt");

#[test]
#[should_panic(expected = "pre-runtime Frontier log is not supported")]
fn block_with_pre_log_is_rejected() {
	use frame_support::traits::{OnFinalize, OnInitialize};
	use scale_codec::Encode;

	let (_, mut ext) = new_test_ext(1);
	ext.execute_with(|| {
		// Any Ethereum block will do: take the one the pallet stores for block 1.
		Ethereum::on_finalize(1);
		let block = crate::CurrentBlock::<Test>::get().expect("block 1 is stored");
		System::deposit_log(sp_runtime::DigestItem::PreRuntime(
			fp_consensus::FRONTIER_ENGINE_ID,
			fp_consensus::PreLog::Block(block).encode(),
		));
		Ethereum::on_initialize(2);
	});
}

#[test]
fn only_extension_versions_from_1_count_their_weight() {
	use fp_self_contained::CheckedSignature;
	use frame_support::weights::Weight;
	use scale_codec::{Decode, DecodeWithMemTracking, Encode};
	use scale_info::TypeInfo;
	use sp_runtime::{
		generic::{self, ExtrinsicFormat},
		impl_tx_ext_default,
		traits::{ExtensionVariant, PipelineAtVers, TransactionExtension},
		AccountId32,
	};

	#[derive(
		Encode,
		Decode,
		DecodeWithMemTracking,
		Clone,
		Eq,
		PartialEq,
		Debug,
		TypeInfo
	)]
	struct Weighs7;
	impl TransactionExtension<RuntimeCall> for Weighs7 {
		const IDENTIFIER: &'static str = "Weighs7";
		type Implicit = ();
		type Val = ();
		type Pre = ();
		fn weight(&self, _: &RuntimeCall) -> Weight {
			Weight::from_parts(7, 0)
		}
		impl_tx_ext_default!(RuntimeCall; validate prepare);
	}
	type V1 = PipelineAtVers<1, Weighs7>;
	type Checked = CheckedExtrinsic<AccountId32, RuntimeCall, Weighs7, H160, V1>;

	let call = RuntimeCall::System(frame_system::Call::remark { remark: vec![] });
	let extension_weight = |signed| {
		Checked {
			signed,
			function: call.clone(),
		}
		.get_dispatch_info()
		.extension_weight
	};
	let seven = Weight::from_parts(7, 0);

	let delegated = |format| extension_weight(CheckedSignature::GenericDelegated(format));
	let v1 = ExtrinsicFormat::General(ExtensionVariant::Other(V1::new(Weighs7)));
	assert_eq!(delegated(v1), seven);
	// Version 0 and the other formats keep Frontier's zero.
	let signed = ExtrinsicFormat::Signed(AccountId32::new([1; 32]), Weighs7);
	assert_eq!(delegated(signed), Weight::zero());
	assert_eq!(
		delegated(ExtrinsicFormat::General(ExtensionVariant::V0(Weighs7))),
		Weight::zero()
	);
	assert_eq!(delegated(ExtrinsicFormat::Bare), Weight::zero());
	assert_eq!(
		extension_weight(CheckedSignature::SelfContained(H160::zero())),
		Weight::zero()
	);

	let unchecked = |extension| {
		fp_self_contained::UncheckedExtrinsic::<AccountId32, RuntimeCall, (), Weighs7, V1>(
			generic::UncheckedExtrinsic::from_parts(
				call.clone(),
				generic::Preamble::General(extension),
			),
		)
		.get_dispatch_info()
		.extension_weight
	};
	assert_eq!(unchecked(ExtensionVariant::Other(V1::new(Weighs7))), seven);
	assert_eq!(unchecked(ExtensionVariant::V0(Weighs7)), Weight::zero());
}
