//

use std::path::PathBuf;

use crate::Error;
use crate::model::common::generate_linker;
use crate::model::{ValueWrapper, common::MemoryManager};

use rush::{Actor, Handler, ActorContext, ActorPath, Message, Event, Response, ActorError};

use wasmtime::{
    Config, Engine, ExternType, Module, Store, Val,
};

use reqwest::Url;
use tokio::fs::File;
use tokio::io::AsyncWriteExt;
use serde::{Serialize, Deserialize};
use borsh::{BorshSerialize, BorshDeserialize};
use tracing::{error, debug};

use std::collections::HashSet;

#[derive(Clone, Debug)]
pub struct ContractBuilder {
    url: String,
    file_path: PathBuf,
}

impl ContractBuilder {

    pub fn new(url: &str, contracts_dir: &str) -> Result<Self, Error> {
        let parsed_url = Url::parse(&url)
            .map_err(|e| Error::Contract(format!("invalid URL {}", e)))?;
        let file_name = parsed_url
            .path_segments()
            .and_then(|segments| segments.last())
            
            .ok_or_else(|| Error::Contract("invalid URL path".to_string()))?;

        Ok(Self { url: url.to_owned(), file_path: PathBuf::from(contracts_dir).join(file_name) })
    }

    pub fn contract_path(&self) -> &PathBuf {
        &self.file_path
    }

    async fn build_contract(&mut self, init_value: ValueWrapper ) -> Result<(), Error> {
        self.download().await?;
        let precompiled = self.check_wasm(init_value).await?;
        let new_path = self.file_path.with_extension("cwasm");
        self.file_path = new_path;
        let mut file = File::create(&self.file_path).await
            .map_err(|e| Error::Contract(format!("create file {}", e)))?;
        file.write_all(&precompiled).await
            .map_err(|e| Error::Contract(format!("write chunk {}", e)))?;
        Ok(())
    }

    async fn download(&mut self) -> Result<(), Error> {
        debug!("Downloading contract from URL: {}", &self.url);
        let mut response = reqwest::get(&self.url).await
            .map_err(|e| Error::Contract(format!("request error {}", e)))?;
        if !response.status().is_success() {
            let status = response.status();
            error!("contract not found: HTTP status {}", status);
            return Err(Error::Contract(format!("contract not found: HTTP status {}", status)));
        }
        let mut file = File::create(&self.file_path).await
            .map_err(|e| Error::Contract(format!("create file {}", e)))?;
        
        while let Some(chunk) = response.chunk().await
            .map_err(|e| Error::Contract(format!("chunk stream {}", e)))? 
        {
            file.write_all(&chunk).await
                .map_err(|e| Error::Contract(format!("write chunk {}", e)))?;
        }
        Ok(())
    }

    async fn check_wasm(
        &self, 
        init_value: ValueWrapper
    ) -> Result<Vec<u8>, Error> {
        // Precompilation and verifying wasm module
        debug!("Precompilation and verifying module {}", self.contract_path().display());
        let contract = tokio::fs::read(&self.file_path).await
            .map_err(|e| {
                error!("read contract file {}", e); 
                Error::Contract(format!("read contract file {}", e)) 
            })?;
    

        // Create the WebAssembly engine
        let engine = Engine::new(&Config::default())
            .map_err(|e| {
                error!("error creating the webassembly engine: {}", e);
                Error::Contract(format!("error creating the engine: {}", e))
            })?;

        // Precompilation
        let contract_bytes = engine.precompile_module(&contract).map_err(|e| {
            Error::Contract(format!(
                "Can not precompile contract {} with wasmtime engine: {}",
                &self.file_path.display(), e
            ))
        })?;

        // Module represents a precompiled WebAssembly program that is ready to be instantiated and executed.
        // This function receives the previous input from Engine::precompile_module, that is why this function can be considered safe.
        let module = unsafe {
            Module::deserialize(&engine, contract_bytes.clone()).map_err(
                |e| {
                    error!("error deserializing the contract in wastime: {}", e);
                    Error::Contract(format!(
                        "Error deserializing the contract in wastime: {}",
                        e
                    ))
                },
            )?
        };

        // Obtain imports
        let imports = module.imports();

        let mut pending_sdk: HashSet<String> = HashSet::from_iter(vec![
            "alloc".to_owned(),
            "write_byte".to_owned(),
            "pointer_len".to_owned(),
            "read_byte".to_owned(),
        ]);
        for import in imports {
            // import must be a function
            match import.ty() {
                ExternType::Func(_) => {
                    if !pending_sdk.remove(import.name()) {
                        error!("Module {} has a function that is not contemplated in the sdk", &self.file_path.display());
                        return Err(Error::Contract(format!(
                            "Module {} has a function that is not contemplated in the sdk",
                            &self.file_path.display()
                        )));
                    }
                }
                _ => {
                    error!("Module {} has an import that is not a function", &self.file_path.display());
                    return Err(Error::Contract(format!(
                        "Module {} has a import that is not function",
                        &self.file_path.display()
                    )));
                }
            }
        }
        if !pending_sdk.is_empty() {
            error!("Module {} has not all imports of sdk", &self.file_path.display());
            return Err(Error::Contract(format!(
                "Module {} has not all imports of sdk",
                &self.file_path.display()
            )));
        }

        // Create a context from the state and the event.
        let mut context = MemoryManager::default();
        let state_bytes = borsh::to_vec(&init_value).map_err(|e| {
            error!("Error when serializing the state using borsh: {}", e);
            Error::Compiler(format!(
                "Error when serializing the state using borsh: {}",
                e
            ))
        })?;
        let state_ptr = context.add_data_raw(&state_bytes) as u32;

        // Container to store and manage the global state of a WebAssembly instance during its execution.
        let mut store = Store::new(&engine, context);

        // Responsible for combining several object files into a single WebAssembly executable file (.wasm).
        let linker = generate_linker(&engine)?;

        // Contract instance.
        let instance =
            linker.instantiate(&mut store, &module).map_err(|e| {
                error!("Error when creating a contract instance: {}", e);
                Error::Contract(format!(
                    "Error when creating a contract instance: {}",
                    e
                ))
            })?;

        // Get access to contract, only to check if main_function exist.
        let _main_contract_entrypoint = instance
            .get_typed_func::<(u32, u32, u32, u32), u32>(
                &mut store,
                "main_function",
            )
            .map_err(|e| {
                error!("Contract entry point not found: {}", e);
                Error::Contract(format!(
                    "Contract entry point not found: {}",
                    e
                ))
            })?;

        // Get access to contract
        let init_contract_entrypoint = instance
            .get_typed_func::<u32, u32>(&mut store, "init_check_function")
            .map_err(|e| {
                error!("Contract entry point not found: {}", e);
                Error::Contract(format!(
                    "Contract entry point not found: {}",
                    e
                ))
            })?;

        // Contract execution
        let result_ptr = init_contract_entrypoint
            .call(&mut store, state_ptr)
            .map_err(|e| {
            error!("Contract execution failed: {}", e);
            Error::Contract(format!("Contract execution failed: {}", e))
        })?;

        // Check contract execution result
        let bytes = store.data().read_data(result_ptr as usize)?;
        let contract_result: ContractResult =
            BorshDeserialize::try_from_slice(bytes).map_err(|e| {
                Error::Compiler(format!(
                    "Can not generate wasm contract result: {}",
                    e
                ))
            })?;
        if !contract_result.success {
            return Err(Error::Contract(format!(
                "Contract execution failed: {}",
                contract_result.error
            )));
        }

        Ok(contract_bytes)
    }
}

#[derive(Clone)] 
pub struct ContractBuild {
    pub init_value: ValueWrapper,
}

impl Message for ContractBuild {}

#[derive(
    Serialize, Deserialize, BorshSerialize, BorshDeserialize, Debug, Clone,
)]
pub struct ContractResult {
    pub success: bool,
    pub error: String,
}

impl Response for ContractResult {}

impl Event for ContractResult {}

#[async_trait::async_trait]
impl Actor for ContractBuilder {
    type Message = ContractBuild;
    type Response = ContractResult;
    type Event = ContractResult;
}

#[async_trait::async_trait]
impl Handler<ContractBuilder> for ContractBuilder {

    async fn handle_message(
        &mut self,
        _sender: ActorPath,
        msg: ContractBuild,
        _ctx: &mut ActorContext<ContractBuilder>,
    ) -> Result<ContractResult, ActorError> {
        todo!()
    }

}

#[cfg(test)]
mod tests {
    
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn test_download() {

        let path = tempfile::tempdir().unwrap();
        let mut builder = ContractBuilder::new(
            "https://www.rust-lang.org/logos/rust-logo-512x512.png", 
            path.path().to_str().unwrap()
        ).unwrap();
        let result = builder.download().await;
        assert!(result.is_ok());
        assert!(path.path().join("rust-logo-512x512.png").exists());
    }

    #[tokio::test]
    async fn test_download_failure() {
        let path = tempfile::tempdir().unwrap();
        let mut builder = ContractBuilder::new(
            "https://www.rust-lang.org/non-existent-file.png", 
            path.path().to_str().unwrap()
        ).unwrap();
        let result = builder.download().await;
        assert!(result.is_err());
    }

    # [tokio::test]
    async fn test_check_wasm_contract() {
        let value = json!(
            {
                "counter": 0
            }
        );
        let init_value = ValueWrapper(value);
        let contract_builder = ContractBuilder::new(
            "https://50.78.110,120:3000/contracts/counter.wasm", 
            "./test_contract"
        ).unwrap();
        assert!(contract_builder.contract_path().exists());

        let result = contract_builder.check_wasm(init_value).await;

        assert!(result.is_ok());

        let bytes = result.unwrap();
        println!("{}", bytes.len() / 1024)
    }
}
