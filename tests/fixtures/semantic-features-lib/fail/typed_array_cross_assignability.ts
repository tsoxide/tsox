declare let int8: Int8Array;
declare let uint8: Uint8Array;
declare let float32: Float32Array;
int8 = uint8; // error TS2322
uint8 = float32; // error TS2322
float32 = int8; // error TS2322
