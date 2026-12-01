interface BadMethodIndex {
  [key: string]: number;
  run(): void; // error TS2411
}
