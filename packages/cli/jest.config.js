/** @type {import('ts-jest').JestConfigWithTsJest} */
module.exports = {
  preset: 'ts-jest',
  testEnvironment: 'node',
  transform: {
    '^.+\\.tsx?$': ['ts-jest', { diagnostics: false }],
  },
  moduleNameMapper: {
    '^@stellar-did-credit/sdk$': '<rootDir>/../sdk/src/index.ts',
    '^@stellar-did-credit/zk-wasm$': '<rootDir>/../sdk/__mocks__/@stellar-did-credit/zk-wasm.js',
  },
  testMatch: ['<rootDir>/src/**/*.test.ts'],
};
