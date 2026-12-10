use std::collections::HashMap;

use wasm_encoder::reencode::{Reencode, RoundtripReencoder};
use wasm_encoder::{
    CodeSection, ConstExpr, DataCountSection, DataSection, ElementSection, Elements, ExportKind,
    ExportSection, Function, FunctionSection, GlobalSection, GlobalType, ImportSection,
    MemorySection, RefType, TableSection, TableType, TypeSection, ValType,
};
use wasmparser::{ExternalKind, Parser, Payload};

pub const RUNTIME: &[u8] = include_bytes!(env!("CHECK_RUNTIME_WASM"));

pub struct Module {
    types: TypeSection,
    imports: ImportSection,
    functions: FunctionSection,
    table_base: u32,
    memories: MemorySection,
    globals: GlobalSection,
    exports: ExportSection,
    elements: ElementSection,
    code: CodeSection,
    data: DataSection,
    runtime_funcs: HashMap<String, u32>,
    next_func: u32,
    next_global: u32,
    slots: Vec<u32>,
    slot_of: HashMap<u32, u32>,
    func_types: HashMap<(Vec<ValType>, Vec<ValType>), u32>,
}

impl Module {
    pub fn new(runtime: &[u8]) -> Self {
        let mut m = Module {
            types: TypeSection::new(),
            imports: ImportSection::new(),
            functions: FunctionSection::new(),
            table_base: 0,
            memories: MemorySection::new(),
            globals: GlobalSection::new(),
            exports: ExportSection::new(),
            elements: ElementSection::new(),
            code: CodeSection::new(),
            data: DataSection::new(),
            runtime_funcs: HashMap::new(),
            next_func: 0,
            next_global: 0,
            slots: Vec::new(),
            slot_of: HashMap::new(),
            func_types: HashMap::new(),
        };
        m.read_runtime(runtime)
            .expect("the runtime is a valid module");
        m
    }

    fn read_runtime(&mut self, runtime: &[u8]) -> Result<(), Box<dyn std::error::Error>> {
        let mut r = RoundtripReencoder;
        for payload in Parser::new(0).parse_all(runtime) {
            match payload? {
                Payload::TypeSection(s) => r.parse_type_section(&mut self.types, s)?,
                Payload::ImportSection(s) => {
                    for import in s.clone().into_imports() {
                        match import?.ty {
                            wasmparser::TypeRef::Func(_) => self.next_func += 1,
                            wasmparser::TypeRef::Global(_) => self.next_global += 1,
                            _ => {}
                        }
                    }
                    r.parse_import_section(&mut self.imports, s)?;
                }
                Payload::FunctionSection(s) => {
                    self.next_func += s.count();
                    r.parse_function_section(&mut self.functions, s)?;
                }
                Payload::TableSection(s) => {
                    for table in s {
                        self.table_base = table?.ty.initial as u32;
                    }
                }
                Payload::MemorySection(s) => r.parse_memory_section(&mut self.memories, s)?,
                Payload::GlobalSection(s) => {
                    self.next_global += s.count();
                    r.parse_global_section(&mut self.globals, s)?;
                }
                Payload::ExportSection(s) => {
                    for export in s {
                        let export = export?;
                        match export.kind {
                            ExternalKind::Func => {
                                self.runtime_funcs
                                    .insert(export.name.to_string(), export.index);
                            }
                            ExternalKind::Memory => {
                                self.exports
                                    .export(export.name, ExportKind::Memory, export.index);
                            }
                            _ => {}
                        }
                    }
                }
                Payload::ElementSection(s) => r.parse_element_section(&mut self.elements, s)?,
                Payload::CodeSectionEntry(body) => r.parse_function_body(&mut self.code, body)?,
                Payload::DataSection(s) => r.parse_data_section(&mut self.data, s)?,
                _ => {}
            }
        }
        Ok(())
    }

    pub fn runtime_func(&self, name: &str) -> Option<u32> {
        self.runtime_funcs.get(name).copied()
    }

    pub fn next_func(&self) -> u32 {
        self.next_func
    }

    pub fn global(&mut self, ty: ValType) -> u32 {
        let zero = match ty {
            ValType::I64 => ConstExpr::i64_const(0),
            ValType::F64 => ConstExpr::f64_const(0.0.into()),
            _ => ConstExpr::i32_const(0),
        };
        let global = GlobalType {
            val_type: ty,
            mutable: true,
            shared: false,
        };
        self.globals.global(global, &zero);
        self.next_global += 1;
        self.next_global - 1
    }

    pub fn func(
        &mut self,
        params: &[ValType],
        results: &[ValType],
        locals: &[ValType],
        body: &[u8],
    ) -> u32 {
        let ty = self.types.len();
        self.types
            .ty()
            .function(params.iter().copied(), results.iter().copied());
        self.functions.function(ty);
        let mut f = Function::new_with_locals_types(locals.iter().copied());
        f.raw(body.iter().copied());
        f.instructions().end();
        self.code.function(&f);
        self.next_func += 1;
        self.next_func - 1
    }

    pub fn func_type(&mut self, params: &[ValType], results: &[ValType]) -> u32 {
        let key = (params.to_vec(), results.to_vec());
        if let Some(&ty) = self.func_types.get(&key) {
            return ty;
        }
        let ty = self.types.len();
        self.types
            .ty()
            .function(params.iter().copied(), results.iter().copied());
        self.func_types.insert(key, ty);
        ty
    }

    pub fn slot_table(&self) -> u32 {
        0
    }

    pub fn slot(&mut self, func: u32) -> u32 {
        if let Some(&slot) = self.slot_of.get(&func) {
            return slot;
        }
        self.slots.push(func);
        let slot = self.table_base + self.slots.len() as u32 - 1;
        self.slot_of.insert(func, slot);
        slot
    }

    pub fn passive_data(&mut self, bytes: &[u8]) -> u32 {
        self.data.passive(bytes.iter().copied());
        self.data.len() - 1
    }

    pub fn export_func(&mut self, name: &str, func: u32) {
        self.exports.export(name, ExportKind::Func, func);
    }

    pub fn finish(mut self) -> Vec<u8> {
        let size = (self.table_base as usize + self.slots.len()) as u64;
        let mut tables = TableSection::new();
        tables.table(TableType {
            element_type: RefType::FUNCREF,
            table64: false,
            minimum: size,
            maximum: Some(size),
            shared: false,
        });
        if !self.slots.is_empty() {
            let slots = std::mem::take(&mut self.slots);
            self.elements.active(
                None,
                &ConstExpr::i32_const(self.table_base as i32),
                Elements::Functions(slots.into()),
            );
        }
        let mut module = wasm_encoder::Module::new();
        module
            .section(&self.types)
            .section(&self.imports)
            .section(&self.functions)
            .section(&tables)
            .section(&self.memories)
            .section(&self.globals)
            .section(&self.exports)
            .section(&self.elements)
            .section(&DataCountSection {
                count: self.data.len(),
            })
            .section(&self.code)
            .section(&self.data);
        module.finish()
    }
}
